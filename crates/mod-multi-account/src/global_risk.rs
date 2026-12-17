//! 全局风控闸（L2）：跨账户的报单频率、保证金占用率、日亏损与组预算。
//!
//! 定位见架构方案 §5.5：账户级 `RiskEngine` 先判，全局闸只做「跨账户约束」，
//! 不替代也不放宽账户级规则；阈值全为 0 时闸门关闭，行为与单账户版本一致。
//!
//! 父单层面的紧急全平也在这里：它跨会话执行，但每笔平仓仍走各自账户的
//! 风控与合规通道，不绕过账户级规则。

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Mutex, RwLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use yixin_core::{Direction, Money, OrderRequest, Side};

use crate::aggregate::aggregate;
use crate::service::MultiAccountService;

/// 全局风控阈值（`config/app.toml` 的 `[multi_account.global_risk]`）。
///
/// 所有字段为 0 表示该条规则关闭：默认全关，避免升级后静默改变既有行为。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ts_rs::TS)]
pub struct GlobalRiskLimits {
    /// 全局每秒最多报单笔数（含群组子单）；0 关闭。
    pub max_orders_per_sec: u32,
    /// 全账户保证金占用率上限（百分比）；0 关闭。
    pub max_gross_margin_pct: f64,
    /// 全账户当日最大亏损（分）；0 关闭。
    pub max_daily_loss: Money,
    /// 单个父单累计手数上限（含重试与同标签追加）；0 关闭。
    pub max_group_lots: i64,
}

impl Default for GlobalRiskLimits {
    fn default() -> Self {
        GlobalRiskLimits {
            max_orders_per_sec: 0,
            max_gross_margin_pct: 0.0,
            max_daily_loss: Money::ZERO,
            max_group_lots: 0,
        }
    }
}

impl GlobalRiskLimits {
    /// 是否有任何一条规则生效。
    pub fn is_enabled(&self) -> bool {
        self.max_orders_per_sec > 0
            || self.max_gross_margin_pct > 0.0
            || self.max_daily_loss > Money::ZERO
            || self.max_group_lots > 0
    }
}

/// 全账户暴露：全局闸的唯一输入，由会话快照汇总而来。
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, ts_rs::TS)]
pub struct GlobalExposure {
    pub equity: Money,
    pub margin: Money,
    /// 日初权益合计：日亏损据此计算。
    pub day_start_equity: Money,
    /// 当前总持仓（多空绝对值之和，手）。
    pub total_lots: i64,
    /// 当日亏损（正数表示亏损额，分）。
    pub daily_loss: Money,
}

/// 单个父单已占用的手数预算。
#[derive(Debug, Clone, Serialize, ts_rs::TS)]
pub struct GroupBudgetUsage {
    pub group_tag: String,
    pub lots: i64,
}

/// 一次全局闸拦截记录：供风控页与合规日志回溯。
#[derive(Debug, Clone, Serialize, ts_rs::TS)]
pub struct GlobalRiskTrip {
    /// 拦截时刻（RFC3339，本地时区）。
    pub at: String,
    /// 触发的规则标识：`rate` / `margin` / `daily_loss` / `group_budget`。
    pub rule: String,
    pub detail: String,
    pub group_tag: Option<String>,
}

/// 全局风控状态快照（UI 轮询与命令返回值）。
#[derive(Debug, Clone, Serialize, ts_rs::TS)]
pub struct GlobalRiskStatus {
    pub limits: GlobalRiskLimits,
    pub exposure: GlobalExposure,
    /// 最近 1 秒内的报单笔数。
    pub orders_last_sec: u32,
    pub groups: Vec<GroupBudgetUsage>,
    /// 最近的拦截记录（最多 [`TRIP_CAP`] 条，按时间正序）。
    pub trips: Vec<GlobalRiskTrip>,
}

/// 全局紧急全平结果：逐账户提交明细。
#[derive(Debug, Clone, Default, Serialize, ts_rs::TS)]
pub struct GlobalFlattenReport {
    /// 参与平仓的账户数。
    pub accounts: usize,
    /// 已提交的委托号（按账户顺序）。
    pub submitted: Vec<u64>,
    /// 被本地风控拒绝的笔数。
    pub rejected: usize,
    /// 失败账户与原因。
    pub failed: Vec<String>,
}

/// 保留的拦截记录条数上限。
pub const TRIP_CAP: usize = 50;

/// 全局风控闸：线程安全的规则状态 + 报单窗口 + 组预算占用。
pub struct GlobalRiskGuard {
    limits: RwLock<GlobalRiskLimits>,
    /// 最近 1 秒的报单时刻，滑动窗口计数。
    order_times: Mutex<VecDeque<Instant>>,
    /// 父单标签 → 已下单手数（累计，不因状态变化回退）。
    groups: Mutex<BTreeMap<String, i64>>,
    trips: Mutex<VecDeque<GlobalRiskTrip>>,
}

impl Default for GlobalRiskGuard {
    fn default() -> Self {
        GlobalRiskGuard::new(GlobalRiskLimits::default())
    }
}

impl GlobalRiskGuard {
    pub fn new(limits: GlobalRiskLimits) -> Self {
        GlobalRiskGuard {
            limits: RwLock::new(limits),
            order_times: Mutex::new(VecDeque::new()),
            groups: Mutex::new(BTreeMap::new()),
            trips: Mutex::new(VecDeque::new()),
        }
    }

    pub fn limits(&self) -> GlobalRiskLimits {
        self.limits.read().map(|l| l.clone()).unwrap_or_default()
    }

    /// 运行时调整阈值：只影响后续请求，不回溯已下单子单。
    pub fn set_limits(&self, limits: GlobalRiskLimits) {
        if let Ok(mut guard) = self.limits.write() {
            *guard = limits;
        }
    }

    /// 提交前校验：全部通过才允许报单；任一规则超限返回可展示的原因。
    pub fn check(
        &self,
        exposure: &GlobalExposure,
        group_tag: &str,
        lots: i64,
    ) -> Result<(), String> {
        let limits = self.limits();
        if !limits.is_enabled() {
            return Ok(());
        }
        if limits.max_orders_per_sec > 0 {
            let used = self.prune_window();
            if used + 1 > limits.max_orders_per_sec as usize {
                let detail = format!(
                    "全局报单频率超限：最近 1 秒已报 {used} 笔，上限 {} 笔/秒",
                    limits.max_orders_per_sec
                );
                self.trip("rate", &detail, Some(group_tag));
                return Err(detail);
            }
        }
        if limits.max_gross_margin_pct > 0.0 && exposure.equity > Money::ZERO {
            let ratio = exposure.margin.cents() as f64 / exposure.equity.cents() as f64 * 100.0;
            if ratio > limits.max_gross_margin_pct {
                let detail = format!(
                    "全局保证金占用率 {ratio:.2}% 超过上限 {:.2}%",
                    limits.max_gross_margin_pct
                );
                self.trip("margin", &detail, Some(group_tag));
                return Err(detail);
            }
        }
        if limits.max_daily_loss > Money::ZERO && exposure.daily_loss > limits.max_daily_loss {
            let detail = format!(
                "全局日亏损 {} 分超过上限 {} 分",
                exposure.daily_loss.cents(),
                limits.max_daily_loss.cents()
            );
            self.trip("daily_loss", &detail, Some(group_tag));
            return Err(detail);
        }
        if limits.max_group_lots > 0 {
            let used = self
                .groups
                .lock()
                .map(|g| g.get(group_tag).copied().unwrap_or(0))
                .unwrap_or(0);
            if used + lots > limits.max_group_lots {
                let detail = format!(
                    "父单 {group_tag} 累计手数 {} 超过单组预算 {} 手",
                    used + lots,
                    limits.max_group_lots
                );
                self.trip("group_budget", &detail, Some(group_tag));
                return Err(detail);
            }
        }
        Ok(())
    }

    /// 报单成功后登记：频率窗口 + 组预算同时累加。
    pub fn record_order(&self, group_tag: &str, lots: i64) {
        if let Ok(mut times) = self.order_times.lock() {
            times.push_back(Instant::now());
        }
        if lots != 0
            && let Ok(mut groups) = self.groups.lock()
        {
            *groups.entry(group_tag.to_string()).or_insert(0) += lots;
        }
    }

    /// 父单结束（全部终态/整组撤销）后释放预算占用。
    pub fn release_group(&self, group_tag: &str) {
        if let Ok(mut groups) = self.groups.lock() {
            groups.remove(group_tag);
        }
    }

    /// 状态快照：暴露值由调用方传入，避免命令层与本模块重复汇总。
    pub fn status(&self, exposure: GlobalExposure) -> GlobalRiskStatus {
        let orders_last_sec = self.prune_window() as u32;
        let groups = self
            .groups
            .lock()
            .map(|g| {
                g.iter()
                    .map(|(group_tag, lots)| GroupBudgetUsage {
                        group_tag: group_tag.clone(),
                        lots: *lots,
                    })
                    .collect()
            })
            .unwrap_or_default();
        let trips = self
            .trips
            .lock()
            .map(|t| t.iter().cloned().collect())
            .unwrap_or_default();
        GlobalRiskStatus {
            limits: self.limits(),
            exposure,
            orders_last_sec,
            groups,
            trips,
        }
    }

    /// 清空拦截记录与频率窗口（组预算不动：它是累计口径）。
    pub fn clear_trips(&self) {
        if let Ok(mut trips) = self.trips.lock() {
            trips.clear();
        }
        if let Ok(mut times) = self.order_times.lock() {
            times.clear();
        }
    }

    /// 丢弃 1 秒之前的报单时刻，返回窗口内笔数。
    fn prune_window(&self) -> usize {
        let Ok(mut times) = self.order_times.lock() else {
            return 0;
        };
        let cutoff = Instant::now() - Duration::from_secs(1);
        while times.front().is_some_and(|at| *at < cutoff) {
            times.pop_front();
        }
        times.len()
    }

    fn trip(&self, rule: &str, detail: &str, group_tag: Option<&str>) {
        let Ok(mut trips) = self.trips.lock() else {
            return;
        };
        if trips.len() >= TRIP_CAP {
            trips.pop_front();
        }
        trips.push_back(GlobalRiskTrip {
            at: chrono::Local::now().to_rfc3339(),
            rule: rule.to_string(),
            detail: detail.to_string(),
            group_tag: group_tag.map(str::to_string),
        });
    }
}

/// 汇总全账户暴露：只读会话快照，不触发任何写入。
pub fn exposure(hub: &MultiAccountService) -> GlobalExposure {
    let snap = aggregate(hub);
    let mut day_start = Money::ZERO;
    let mut daily_loss = Money::ZERO;
    for session in hub.all_sessions() {
        if let Some(live) = session.snapshot().live {
            day_start = day_start + live.day_start_equity;
            let loss = live.day_start_equity.cents() - live.account.equity.cents();
            if loss > 0 {
                daily_loss = daily_loss + Money(loss);
            }
        }
    }
    GlobalExposure {
        equity: snap.equity,
        margin: snap.margin,
        day_start_equity: day_start,
        total_lots: snap.gross_lots,
        daily_loss,
    }
}

/// 全局紧急全平：逐账户按市价平掉全部持仓。
///
/// 这是最高危操作，调用方必须先完成二次确认；每笔平仓仍走账户级风控，
/// 被拒只计数，不影响其他账户。
pub fn flatten_all(hub: &MultiAccountService) -> GlobalFlattenReport {
    let mut report = GlobalFlattenReport::default();
    for session in hub.all_sessions() {
        if !session.is_running() {
            continue;
        }
        let name = session
            .account_name()
            .map(str::to_string)
            .or_else(|| session.account().map(|a| a.as_str().to_string()))
            .unwrap_or_else(|| "默认会话".into());
        let outcome = session.service(|service| {
            let mut submitted = Vec::new();
            let mut rejected = 0usize;
            for position in service.positions().into_iter().filter(|p| !p.is_empty()) {
                let direction = match position.side {
                    Side::Long => Direction::Sell,
                    Side::Short => Direction::Buy,
                };
                let legs = yixin_scope_mod_strategy_trading::close_legs(&position, None, None)
                    .map_err(|e| e.to_string())?;
                for (qty, offset) in legs {
                    let request =
                        OrderRequest::market(position.instrument.clone(), direction, offset, qty)
                            .with_combo(Some("global-flatten".to_string()));
                    match service.place(request).map_err(|e| e.to_string())? {
                        Some(id) => submitted.push(id),
                        None => rejected += 1,
                    }
                }
            }
            Ok((submitted, rejected))
        });
        match outcome {
            Ok((submitted, rejected)) => {
                report.accounts += 1;
                report.submitted.extend(submitted);
                report.rejected += rejected;
            }
            Err(e) => report.failed.push(format!("{name}：{e}")),
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limits() -> GlobalRiskLimits {
        GlobalRiskLimits {
            max_orders_per_sec: 2,
            max_gross_margin_pct: 50.0,
            max_daily_loss: Money(1_000),
            max_group_lots: 5,
        }
    }

    fn exposure_of(equity: i64, margin: i64, loss: i64) -> GlobalExposure {
        GlobalExposure {
            equity: Money(equity),
            margin: Money(margin),
            day_start_equity: Money(equity + loss),
            total_lots: 3,
            daily_loss: Money(loss),
        }
    }

    #[test]
    fn 阈值全为零时闸门关闭() {
        let guard = GlobalRiskGuard::default();
        assert!(guard.check(&exposure_of(1, 2, 3), "grp", 100).is_ok());
        assert!(!GlobalRiskLimits::default().is_enabled());
    }

    #[test]
    fn 报单频率按滑动窗口拦截() {
        let guard = GlobalRiskGuard::new(limits());
        let exp = exposure_of(1_000_000, 0, 0);
        assert!(guard.check(&exp, "grp-a", 1).is_ok());
        guard.record_order("grp-a", 1);
        assert!(guard.check(&exp, "grp-a", 1).is_ok());
        guard.record_order("grp-a", 1);
        let err = guard.check(&exp, "grp-a", 1).unwrap_err();
        assert!(err.contains("频率"), "{err}");
        assert_eq!(guard.status(exp).trips.len(), 1);
    }

    #[test]
    fn 保证金占用率与日亏损分别拦截() {
        let guard = GlobalRiskGuard::new(limits());
        let margin = guard
            .check(&exposure_of(100_000, 60_000, 0), "grp", 1)
            .unwrap_err();
        assert!(margin.contains("保证金占用率"), "{margin}");
        let loss = guard
            .check(&exposure_of(100_000, 0, 2_000), "grp", 1)
            .unwrap_err();
        assert!(loss.contains("日亏损"), "{loss}");
    }

    #[test]
    fn 单组预算累计且可释放() {
        let guard = GlobalRiskGuard::new(limits());
        let exp = exposure_of(1_000_000, 0, 0);
        guard.record_order("grp-b", 4);
        let err = guard.check(&exp, "grp-b", 2).unwrap_err();
        assert!(err.contains("单组预算"), "{err}");
        guard.release_group("grp-b");
        assert!(guard.check(&exp, "grp-b", 2).is_ok());
        // 其他标签的占用互不影响。
        assert!(guard.check(&exp, "grp-c", 4).is_ok());
    }

    #[test]
    fn 清除拦截记录不动组预算() {
        let guard = GlobalRiskGuard::new(limits());
        let exp = exposure_of(100_000, 60_000, 0);
        assert!(guard.check(&exp, "grp-d", 1).is_err());
        guard.record_order("grp-d", 3);
        guard.clear_trips();
        let status = guard.status(exp);
        assert!(status.trips.is_empty());
        assert_eq!(status.groups.len(), 1);
        assert_eq!(status.groups[0].lots, 3);
    }
}
