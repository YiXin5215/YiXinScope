use std::collections::{BTreeMap, HashMap, VecDeque};

use chrono::NaiveDate;
use yixin_core::{Money, Offset, OrderId, OrderRequest, OrderType, Price};

use crate::limits::{RiskContext, RiskLimits};
use crate::monitor::{AlertCode, AlertLevel, RiskAlert};
use crate::reject::{RiskAuditEntry, RiskReject, RiskRejectCode};
use crate::stats::{InstrumentStats, RiskStats};

/// sliding 窗口保留时长：频控只需要 1 秒，统计页要“近 1 小时”，取最大者
/// 统一保留，无需第二套时间序列。
const WINDOW_RETENTION_SECS: i64 = 3_600;
/// 笔数类告警的保留条数（与 `RiskMonitor` 一致）。
const ALERT_CAP: usize = 200;

/// 熔断来源。多个来源可同时生效，解除时需逐一解除；
/// 声明顺序即优先级，排在后面的优先级更高（对外展示用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum HaltSource {
    /// 外部原因：柜台断线。
    External,
    /// 行情断流：tick 停止到达，本地价格与止损判断已不可信。
    MarketData,
    /// 保证金监控等风控指标越界。
    Margin,
    /// 组合预算组越界（组内共享保证金/名义敞口预算）。
    GroupBudget,
    /// 当日亏损达到上限。
    DailyLoss,
    /// 人工急停（全撤 + 停止开仓）。
    Manual,
}

#[derive(Debug, Clone)]
pub struct RiskEngine {
    limits: RiskLimits,
    day: Option<NaiveDate>,
    orders_today: u32,
    cancels_today: u32,
    /// 当日被本地风控拒绝的报单 / 撤单笔数（含频控、熔断、资金不足等）。
    rejected_today: u32,
    cancel_rejected_today: u32,
    /// 当日重复指令笔数（选测项「重复报单监测」）。
    dup_orders_today: u32,
    dup_cancels_today: u32,
    /// 重复报单指纹（合约+方向+开平+价格+数量）→ 窗口内出现时刻。
    dup_orders: HashMap<String, VecDeque<chrono::NaiveDateTime>>,
    /// 重复撤单：委托号 → 窗口内撤单请求时刻。
    dup_cancels: HashMap<OrderId, VecDeque<chrono::NaiveDateTime>>,
    /// 分合约当日报撤单计数：合约代码 → (报单笔数, 撤单笔数)。
    instrument_counts: BTreeMap<String, (u32, u32)>,
    /// 当日是否已发过笔数预警：每级只提示一次，`roll_day` 时复位。
    warned_orders: bool,
    warned_cancels: bool,
    warned_total: bool,
    /// 笔数类告警，在快照出口与 `RiskMonitor` 的账户级告警合并下发。
    count_alerts: Vec<RiskAlert>,
    /// 当前生效的熔断来源及其原因。用集合而非单值：人工急停与行情断流
    /// 可能同时生效，单值会让后到的来源覆盖先到的，导致解除时误放行。
    halt_reasons: BTreeMap<HaltSource, String>,
    audit: Vec<RiskAuditEntry>,
    /// 报单/撤单时间窗口：1 秒滑动窗口用频控，同时供分钟/小时统计。
    orders_window: VecDeque<chrono::NaiveDateTime>,
    cancels_window: VecDeque<chrono::NaiveDateTime>,
    /// 最近一次报单/撤单时刻（快照展示用）。
    last_order_ts: Option<chrono::NaiveDateTime>,
    last_cancel_ts: Option<chrono::NaiveDateTime>,
}

impl RiskEngine {
    pub fn new(limits: RiskLimits) -> Self {
        RiskEngine {
            limits,
            day: None,
            orders_today: 0,
            cancels_today: 0,
            rejected_today: 0,
            cancel_rejected_today: 0,
            dup_orders_today: 0,
            dup_cancels_today: 0,
            dup_orders: HashMap::new(),
            dup_cancels: HashMap::new(),
            instrument_counts: BTreeMap::new(),
            warned_orders: false,
            warned_cancels: false,
            warned_total: false,
            count_alerts: Vec::new(),
            halt_reasons: BTreeMap::new(),
            audit: Vec::new(),
            orders_window: VecDeque::new(),
            cancels_window: VecDeque::new(),
            last_order_ts: None,
            last_cancel_ts: None,
        }
    }

    pub fn limits(&self) -> &RiskLimits {
        &self.limits
    }

    pub fn is_halted(&self) -> bool {
        !self.halt_reasons.is_empty()
    }

    /// 当前优先展示的熔断原因（取优先级最高的来源）。
    pub fn halt_reason(&self) -> Option<&str> {
        self.halt_reasons.last_key_value().map(|(_, r)| r.as_str())
    }

    /// 当前优先级最高的熔断来源。
    pub fn halt_source(&self) -> Option<HaltSource> {
        self.halt_reasons.last_key_value().map(|(s, _)| *s)
    }

    /// 指定来源是否正在生效（与其它来源无关）。
    pub fn is_halted_by(&self, source: HaltSource) -> bool {
        self.halt_reasons.contains_key(&source)
    }

    pub fn audit(&self) -> &[RiskAuditEntry] {
        &self.audit
    }

    /// 交易日切换：清零计数、解除熔断。
    pub fn roll_day(&mut self, day: NaiveDate) {
        if self.day != Some(day) {
            self.day = Some(day);
            self.orders_today = 0;
            self.cancels_today = 0;
            self.rejected_today = 0;
            self.cancel_rejected_today = 0;
            self.dup_orders_today = 0;
            self.dup_cancels_today = 0;
            self.dup_orders.clear();
            self.dup_cancels.clear();
            self.instrument_counts.clear();
            self.warned_orders = false;
            self.warned_cancels = false;
            self.warned_total = false;
            self.halt_reasons.clear();
            self.orders_window.clear();
            self.cancels_window.clear();
        }
    }

    /// 每日盈亏更新；触发日内最大亏损则熔断开仓。
    pub fn update_day_pnl(&mut self, day: NaiveDate, day_pnl: Money) {
        self.roll_day(day);
        let limit = Money::from_yuan(self.limits.max_daily_loss);
        if limit.cents() > 0
            && day_pnl <= -limit
            && !self.halt_reasons.contains_key(&HaltSource::DailyLoss)
        {
            let reason = format!(
                "当日亏损 {:.2} 元达到上限 {:.2} 元，已停止开仓",
                (-day_pnl).yuan(),
                limit.yuan()
            );
            self.halt_reasons.insert(HaltSource::DailyLoss, reason);
            tracing::warn!(
                day = %day,
                pnl = day_pnl.yuan(),
                limit = limit.yuan(),
                "触发日内亏损熔断"
            );
        }
    }

    /// 指定来源的熔断。多个来源互不覆盖，各自记录原因。
    pub fn halt_with(&mut self, source: HaltSource, reason: impl Into<String>) {
        let reason = reason.into();
        match self.halt_reasons.get(&source) {
            Some(prev) if *prev == reason => return,
            _ => {
                tracing::warn!(?source, %reason, "熔断开仓");
                self.halt_reasons.insert(source, reason);
            }
        }
    }

    /// 解除指定来源的熔断；日内亏损熔断不在此列（只能由 `roll_day` 解除）。
    /// 仍有其它来源生效时保持熔断，返回是否真的解除。
    pub fn resume(&mut self, source: HaltSource) -> bool {
        if source == HaltSource::DailyLoss {
            return false;
        }
        if self.halt_reasons.remove(&source).is_none() {
            return false;
        }
        tracing::info!(?source, remaining = self.halt_reasons.len(), "解除熔断来源");
        true
    }

    /// 下单前校验。`Ok(())` 表示放行并已计入当日报单数。
    pub fn check(&mut self, req: &OrderRequest, ctx: &RiskContext<'_>) -> Result<(), RiskReject> {
        let day = ctx.now.date();
        self.roll_day(day);
        self.prune_windows(ctx.now);

        let result = self
            .check_inner(req, ctx)
            .and_then(|_| self.check_second_rate(ctx.now));
        self.audit.push(RiskAuditEntry {
            ts: ctx.now,
            instrument: req.instrument.to_string(),
            summary: format!(
                "{:?} {:?} {}手 @ {:?}",
                req.direction, req.offset, req.qty, req.price
            ),
            accepted: result.is_ok(),
            reason: result.as_ref().err().map(|r| r.to_string()),
        });
        if self.audit.len() > 10_000 {
            self.audit.drain(0..5_000);
        }
        if result.is_ok() {
            self.orders_today += 1;
            self.orders_window.push_back(ctx.now);
            self.last_order_ts = Some(ctx.now);
            self.count_instrument(&req.instrument.to_string(), true);
            self.note_duplicate_order(req, ctx.now);
            self.maybe_warn_orders(ctx.now);
            self.maybe_warn_total(ctx.now);
        } else {
            self.rejected_today = self.rejected_today.saturating_add(1);
        }
        result
    }

    /// 当日/分钟/小时报撤单计数快照；`now` 用于滑动窗口过滤。
    pub fn stats(&self, now: chrono::NaiveDateTime) -> RiskStats {
        RiskStats {
            day: self.day,
            orders_today: self.orders_today,
            cancels_today: self.cancels_today,
            requests_today: self.orders_today.saturating_add(self.cancels_today),
            rejected_today: self.rejected_today,
            cancel_rejected_today: self.cancel_rejected_today,
            dup_orders_today: self.dup_orders_today,
            dup_cancels_today: self.dup_cancels_today,
            dup_window_secs: self.limits.dup_window_secs,
            orders_last_min: count_window(&self.orders_window, now, 60),
            cancels_last_min: count_window(&self.cancels_window, now, 60),
            orders_last_hour: count_window(&self.orders_window, now, 3_600),
            cancels_last_hour: count_window(&self.cancels_window, now, 3_600),
            max_orders_per_day: self.limits.max_orders_per_day,
            max_cancels_per_day: self.limits.max_cancels_per_day,
            max_requests_per_day: self.limits.max_requests_per_day,
            order_warn_pct: self.limits.order_warn_pct,
            cancel_warn_pct: self.limits.cancel_warn_pct,
            total_warn_pct: self.limits.total_warn_pct,
            by_instrument: self
                .instrument_counts
                .iter()
                .map(|(instrument, (orders, cancels))| InstrumentStats {
                    instrument: instrument.clone(),
                    orders_today: *orders,
                    cancels_today: *cancels,
                })
                .collect(),
            last_order_ts: self.last_order_ts,
            last_cancel_ts: self.last_cancel_ts,
        }
    }

    /// 笔数类告警历史（新的在后，最多 200 条）。
    pub fn count_alerts(&self) -> &[RiskAlert] {
        &self.count_alerts
    }

    /// 预警线：`ceil(上限 × 比例)`，至少 1 笔；关闭时返回 `None`。
    fn warn_line(limit: u32, pct: f64) -> Option<u32> {
        if limit == 0 || pct <= 0.0 {
            return None;
        }
        Some(((limit as f64) * pct).ceil() as u32).map(|n| n.max(1))
    }

    /// 重复报单指纹：方向/数量/价格均相同的指令计为重复（报告口径）。
    ///
    /// 用字符串键避开 `Direction`/`Offset`/`Price` 的 Hash 约束；价格取 tick
    /// 整数，与引擎内部表示同源，不会有浮点误差。
    fn note_duplicate_order(&mut self, req: &OrderRequest, now: chrono::NaiveDateTime) {
        let window = self.limits.dup_window_secs;
        if window == 0 {
            return;
        }
        let ticks = req.price.map(|p| p.ticks());
        let key = format!(
            "{}|{:?}|{:?}|{:?}|{}",
            req.instrument, req.direction, req.offset, ticks, req.qty
        );
        let queue = self.dup_orders.entry(key).or_default();
        prune_window(queue, now, window);
        queue.push_back(now);
        let hits = queue.len();
        if hits < 2 {
            return;
        }
        self.dup_orders_today = self.dup_orders_today.saturating_add(1);
        // 只在窗口内首次出现重复时告警，否则高频重复报单会刷屏。
        if hits == 2 {
            self.push_alert(
                now,
                AlertLevel::Warning,
                AlertCode::DuplicateOrderWarning,
                format!(
                    "{window} 秒内第 2 次相同报单：{} {:?} {:?} {} 手 @ {:?}",
                    req.instrument, req.direction, req.offset, req.qty, ticks
                ),
            );
        }
    }

    /// 重复撤单：同一委托号在窗口内被重复提交撤单请求。
    fn note_duplicate_cancel(
        &mut self,
        order_id: OrderId,
        instrument: &str,
        now: chrono::NaiveDateTime,
    ) {
        let window = self.limits.dup_window_secs;
        if window == 0 {
            return;
        }
        let queue = self.dup_cancels.entry(order_id).or_default();
        prune_window(queue, now, window);
        queue.push_back(now);
        let hits = queue.len();
        if hits < 2 {
            return;
        }
        self.dup_cancels_today = self.dup_cancels_today.saturating_add(1);
        if hits == 2 {
            self.push_alert(
                now,
                AlertLevel::Warning,
                AlertCode::DuplicateOrderWarning,
                format!("{window} 秒内第 2 次撤销同一委托 #{order_id}（{instrument}）"),
            );
        }
    }

    /// 当日首次达到报单预警线时提示一次；超上限由 `check_inner` 直接拒单。
    fn maybe_warn_orders(&mut self, now: chrono::NaiveDateTime) {
        if self.warned_orders {
            return;
        }
        let Some(line) =
            Self::warn_line(self.limits.max_orders_per_day, self.limits.order_warn_pct)
        else {
            return;
        };
        if self.orders_today < line {
            return;
        }
        self.warned_orders = true;
        self.push_alert(
            now,
            AlertLevel::Warning,
            AlertCode::OrderCountWarning,
            format!(
                "当日报单 {} 笔达到预警线 {} 笔（上限 {} 笔），请控制下单频率",
                self.orders_today, line, self.limits.max_orders_per_day
            ),
        );
    }

    /// 当日首次达到撤单预警线时提示一次。
    fn maybe_warn_cancels(&mut self, now: chrono::NaiveDateTime) {
        if self.warned_cancels {
            return;
        }
        let Some(line) =
            Self::warn_line(self.limits.max_cancels_per_day, self.limits.cancel_warn_pct)
        else {
            return;
        };
        if self.cancels_today < line {
            return;
        }
        self.warned_cancels = true;
        self.push_alert(
            now,
            AlertLevel::Warning,
            AlertCode::CancelCountWarning,
            format!(
                "当日撤单 {} 笔达到预警线 {} 笔（上限 {} 笔），请控制撤单频率",
                self.cancels_today, line, self.limits.max_cancels_per_day
            ),
        );
    }

    /// 当日首次达到「报单 + 撤单」合计预警线时提示一次。
    fn maybe_warn_total(&mut self, now: chrono::NaiveDateTime) {
        if self.warned_total {
            return;
        }
        let Some(line) =
            Self::warn_line(self.limits.max_requests_per_day, self.limits.total_warn_pct)
        else {
            return;
        };
        let total = self.orders_today.saturating_add(self.cancels_today);
        if total < line {
            return;
        }
        self.warned_total = true;
        self.push_alert(
            now,
            AlertLevel::Warning,
            AlertCode::TotalCountWarning,
            format!(
                "当日报撤单合计 {total} 笔（报单 {} + 撤单 {}）达到预警线 {line} 笔（上限 {} 笔），请控制交易频率",
                self.orders_today, self.cancels_today, self.limits.max_requests_per_day
            ),
        );
    }

    /// 记录分合约报撤单笔数（合约维度统计口径）。
    fn count_instrument(&mut self, instrument: &str, is_order: bool) {
        let slot = self
            .instrument_counts
            .entry(instrument.to_string())
            .or_insert((0, 0));
        if is_order {
            slot.0 = slot.0.saturating_add(1);
        } else {
            slot.1 = slot.1.saturating_add(1);
        }
    }

    /// 记入笔数告警并同步写运行日志（日志文件是人工取证入口）。
    fn push_alert(
        &mut self,
        now: chrono::NaiveDateTime,
        level: AlertLevel,
        code: AlertCode,
        message: String,
    ) {
        tracing::warn!(?code, %message, "交易笔数预警");
        self.count_alerts.push(RiskAlert {
            ts: now,
            level,
            code,
            message,
        });
        if self.count_alerts.len() > ALERT_CAP {
            self.count_alerts.drain(0..ALERT_CAP / 2);
        }
    }

    /// 丢弃超过保留时长的窗口记录。时钟回退时保留原记录，避免误清空配额。
    ///
    /// 保留 1 小时（而不是 1 秒）：频控按时间过滤只取 1 秒内的记录，
    /// 保留部分同时供统计页的分钟/小时计数使用。
    fn prune_windows(&mut self, now: chrono::NaiveDateTime) {
        for w in [&mut self.orders_window, &mut self.cancels_window] {
            while let Some(front) = w.front().copied() {
                if (now - front).num_seconds() < WINDOW_RETENTION_SECS {
                    break;
                }
                w.pop_front();
            }
        }
    }

    /// 每秒报单频控：柜台/交易所会直接拒单甚至处罚，必须在本地拦截。
    fn check_second_rate(&self, now: chrono::NaiveDateTime) -> Result<(), RiskReject> {
        let limit = self.limits.max_orders_per_sec;
        if limit > 0 {
            let used = self
                .orders_window
                .iter()
                .filter(|t| (now - **t).num_milliseconds() < 1_000)
                .count() as u32;
            if used >= limit {
                return Err(RiskReject::new(
                    RiskRejectCode::OrderRateLimit,
                    format!("每秒报单已达 {limit} 笔上限，请稍后重试"),
                ));
            }
        }
        Ok(())
    }

    fn check_inner(&self, req: &OrderRequest, ctx: &RiskContext<'_>) -> Result<(), RiskReject> {
        if req.qty <= 0 {
            return Err(RiskReject::new(
                RiskRejectCode::InvalidOrder,
                "手数必须大于 0",
            ));
        }
        if req.order_type == OrderType::Limit && req.price.is_none() {
            return Err(RiskReject::new(
                RiskRejectCode::InvalidOrder,
                "限价单缺少价格",
            ));
        }

        if self.is_halted() && req.offset == Offset::Open {
            return Err(RiskReject::new(
                RiskRejectCode::Halted,
                self.halt_reason()
                    .map(str::to_string)
                    .unwrap_or_else(|| "风控熔断中".to_string()),
            ));
        }

        if req.qty > self.limits.max_order_qty {
            return Err(RiskReject::new(
                RiskRejectCode::OrderTooLarge,
                format!("单笔 {} 手超过上限 {}", req.qty, self.limits.max_order_qty),
            ));
        }

        if self.limits.max_orders_per_day > 0 && self.orders_today >= self.limits.max_orders_per_day
        {
            return Err(RiskReject::new(
                RiskRejectCode::OrderRateLimit,
                format!("当日报单已达 {} 笔上限", self.limits.max_orders_per_day),
            ));
        }

        // 监管口径「报单 + 撤单合计笔数」上限：与单日单项上限并行生效。
        if self.limits.max_requests_per_day > 0 {
            let total = self.orders_today.saturating_add(self.cancels_today);
            if total >= self.limits.max_requests_per_day {
                return Err(RiskReject::new(
                    RiskRejectCode::DailyRequestLimit,
                    format!(
                        "当日报撤单合计 {total} 笔（报单 {} + 撤单 {}）已达上限 {} 笔",
                        self.orders_today, self.cancels_today, self.limits.max_requests_per_day
                    ),
                ));
            }
        }

        // 开仓才增加敞口；平仓必然降低风控压力。
        if req.offset == Offset::Open {
            let projected = (ctx.net_position + req.qty * req.direction.sign()).abs();
            if projected > self.limits.max_position_qty {
                return Err(RiskReject::new(
                    RiskRejectCode::PositionLimit,
                    format!(
                        "预计净持仓 {} 手超过上限 {}",
                        projected, self.limits.max_position_qty
                    ),
                ));
            }
        }

        if let Some(spec) = ctx.spec {
            if self.limits.enforce_sessions && !spec.is_in_session(ctx.now.time()) {
                return Err(RiskReject::new(
                    RiskRejectCode::OutOfSession,
                    format!("{} 不在交易时段", ctx.now.time()),
                ));
            }
            if req.offset == Offset::Open {
                let price = req.price.or(ctx.last_price).unwrap_or(Price::ZERO);
                // 期权买方占用权利金、卖方占用保证金；期货仍为保证金。
                let need = spec.open_cost(price, req.qty, req.direction, None)
                    + spec.commission(price, req.qty, req.offset, false);
                if need > ctx.available {
                    return Err(RiskReject::new(
                        RiskRejectCode::InsufficientFunds,
                        format!(
                            "需要 {:.2} 元，可用 {:.2} 元",
                            need.yuan(),
                            ctx.available.yuan()
                        ),
                    ));
                }
            }
        }

        if let (Some(price), Some(last)) = (req.price, ctx.last_price) {
            if last.ticks() > 0 && self.limits.max_price_deviation_pct > 0.0 {
                let dev = ((price.ticks() - last.ticks()).abs() as f64) / (last.ticks() as f64);
                if dev > self.limits.max_price_deviation_pct {
                    return Err(RiskReject::new(
                        RiskRejectCode::PriceDeviation,
                        format!(
                            "限价 {:.2} 偏离最新价 {:.2} 达到 {:.2}%",
                            price.ticks(),
                            last.ticks(),
                            dev * 100.0
                        ),
                    ));
                }
            }
        }

        Ok(())
    }

    /// 撤单被拒的统一留痕：计数 + 审计 + 返回错误。
    fn reject_cancel(
        &mut self,
        now: chrono::NaiveDateTime,
        instrument: &str,
        reject: RiskReject,
    ) -> Result<(), RiskReject> {
        self.cancel_rejected_today = self.cancel_rejected_today.saturating_add(1);
        self.audit.push(RiskAuditEntry {
            ts: now,
            instrument: instrument.to_string(),
            summary: "撤单".into(),
            accepted: false,
            reason: Some(reject.to_string()),
        });
        Err(reject)
    }

    /// 撤单前校验：限制频次 + 重复撤单监测。
    ///
    /// `order_id` 用于判定「同一委托在窗口内被重复提交撤单」。
    pub fn check_cancel(
        &mut self,
        now: chrono::NaiveDateTime,
        instrument: &str,
        order_id: OrderId,
    ) -> Result<(), RiskReject> {
        self.roll_day(now.date());
        self.prune_windows(now);
        if self.limits.max_cancels_per_day > 0
            && self.cancels_today >= self.limits.max_cancels_per_day
        {
            let reject = RiskReject::new(
                RiskRejectCode::CancelRateLimit,
                format!("当日撤单已达 {} 笔上限", self.limits.max_cancels_per_day),
            );
            return self.reject_cancel(now, instrument, reject);
        }
        // 监管口径「报单 + 撤单合计笔数」上限同样约束撤单。
        if self.limits.max_requests_per_day > 0 {
            let total = self.orders_today.saturating_add(self.cancels_today);
            if total >= self.limits.max_requests_per_day {
                let reject = RiskReject::new(
                    RiskRejectCode::DailyRequestLimit,
                    format!(
                        "当日报撤单合计 {total} 笔（报单 {} + 撤单 {}）已达上限 {} 笔，撤单被拒",
                        self.orders_today, self.cancels_today, self.limits.max_requests_per_day
                    ),
                );
                return self.reject_cancel(now, instrument, reject);
            }
        }
        let per_sec = self.limits.max_cancels_per_sec;
        if per_sec > 0 {
            let used = self
                .cancels_window
                .iter()
                .filter(|t| (now - **t).num_milliseconds() < 1_000)
                .count() as u32;
            if used >= per_sec {
                let reject = RiskReject::new(
                    RiskRejectCode::CancelRateLimit,
                    format!("每秒撤单已达 {per_sec} 笔上限，请稍后重试"),
                );
                return self.reject_cancel(now, instrument, reject);
            }
        }
        self.cancels_today += 1;
        self.cancels_window.push_back(now);
        self.last_cancel_ts = Some(now);
        self.count_instrument(instrument, false);
        self.note_duplicate_cancel(order_id, instrument, now);
        self.maybe_warn_cancels(now);
        self.maybe_warn_total(now);
        self.audit.push(RiskAuditEntry {
            ts: now,
            instrument: instrument.to_string(),
            summary: "撤单".into(),
            accepted: true,
            reason: None,
        });
        Ok(())
    }
}

impl Default for RiskEngine {
    fn default() -> Self {
        Self::new(RiskLimits::default())
    }
}

/// 统计窗口内的事件数；时钟回退（`now` 早于记录）时也算在窗口内，
/// 与频控口径一致。
fn count_window(
    window: &VecDeque<chrono::NaiveDateTime>,
    now: chrono::NaiveDateTime,
    secs: i64,
) -> u32 {
    window
        .iter()
        .filter(|t| (now - **t).num_seconds() < secs)
        .count() as u32
}

/// 丢弃超过判定窗口的旧记录（重复指令判定用）。
fn prune_window(
    window: &mut VecDeque<chrono::NaiveDateTime>,
    now: chrono::NaiveDateTime,
    window_secs: u32,
) {
    while let Some(front) = window.front().copied() {
        if (now - front).num_seconds() < window_secs as i64 {
            break;
        }
        window.pop_front();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDateTime;
    use yixin_core::{CommissionRate, Direction, InstrumentId, InstrumentSpec};

    fn spec() -> InstrumentSpec {
        InstrumentSpec {
            id: "SHFE.rb".parse().unwrap(),
            name: "rb".into(),
            tick_size: 1.0,
            multiplier: 10,
            margin_rate: 0.1,
            commission_open: CommissionRate::Ratio(0.0001),
            commission_close: CommissionRate::Ratio(0.0001),
            commission_close_today: None,
            session: vec!["09:00-15:00".parse().unwrap()],
            price_limit_pct: 0.07,
            option: None,
        }
    }

    fn now() -> NaiveDateTime {
        NaiveDate::from_ymd_opt(2026, 11, 13)
            .unwrap()
            .and_hms_opt(10, 0, 0)
            .unwrap()
    }

    fn req(qty: i64) -> OrderRequest {
        OrderRequest::market(
            InstrumentId::parse("SHFE.rb2601").unwrap(),
            Direction::Buy,
            Offset::Open,
            qty,
        )
    }

    fn ctx<'a>(spec: &'a InstrumentSpec) -> RiskContext<'a> {
        RiskContext {
            spec: Some(spec),
            last_price: Some(Price(3000)),
            net_position: 0,
            available: Money::from_yuan(1_000_000.0),
            day_pnl: Money::ZERO,
            now: now(),
        }
    }

    #[test]
    fn accepts_normal_order() {
        let sp = spec();
        let mut r = RiskEngine::new(RiskLimits::default());
        assert!(r.check(&req(2), &ctx(&sp)).is_ok());
        assert_eq!(r.orders_today, 1);
    }

    #[test]
    fn rejects_oversized_order() {
        let sp = spec();
        let mut r = RiskEngine::new(RiskLimits::default());
        let err = r.check(&req(10_000), &ctx(&sp)).unwrap_err();
        assert_eq!(err.code, RiskRejectCode::OrderTooLarge);
        assert_eq!(r.orders_today, 0);
    }

    #[test]
    fn rejects_closed_session() {
        let sp = spec();
        let mut r = RiskEngine::new(RiskLimits::default());
        let mut c = ctx(&sp);
        c.now = now().date().and_hms_opt(20, 0, 0).unwrap();
        assert_eq!(
            r.check(&req(1), &c).unwrap_err().code,
            RiskRejectCode::OutOfSession
        );
    }

    #[test]
    fn rejects_insufficient_funds() {
        let sp = spec();
        let mut r = RiskEngine::new(RiskLimits::default());
        let mut c = ctx(&sp);
        c.available = Money::from_yuan(100.0);
        assert_eq!(
            r.check(&req(1), &c).unwrap_err().code,
            RiskRejectCode::InsufficientFunds
        );
    }

    #[test]
    fn daily_loss_halts_opening_but_allows_closing() {
        let sp = spec();
        let mut r = RiskEngine::new(RiskLimits::default());
        r.update_day_pnl(now().date(), Money::from_yuan(-99_999.0));
        assert!(r.is_halted());
        assert_eq!(
            r.check(&req(1), &ctx(&sp)).unwrap_err().code,
            RiskRejectCode::Halted
        );
        let close = OrderRequest::market(
            InstrumentId::parse("SHFE.rb2601").unwrap(),
            Direction::Sell,
            Offset::Close,
            1,
        );
        assert!(r.check(&close, &ctx(&sp)).is_ok());
    }

    #[test]
    fn price_deviation_is_checked_for_limit_orders() {
        let sp = spec();
        let mut r = RiskEngine::new(RiskLimits::default());
        let bad = OrderRequest::limit(
            InstrumentId::parse("SHFE.rb2601").unwrap(),
            Direction::Buy,
            Offset::Open,
            Price(3300),
            1,
        );
        assert_eq!(
            r.check(&bad, &ctx(&sp)).unwrap_err().code,
            RiskRejectCode::PriceDeviation
        );
        let ok = OrderRequest::limit(
            InstrumentId::parse("SHFE.rb2601").unwrap(),
            Direction::Buy,
            Offset::Open,
            Price(3010),
            1,
        );
        assert!(r.check(&ok, &ctx(&sp)).is_ok());
    }

    #[test]
    fn cancel_rate_limit() {
        let mut r = RiskEngine::new(RiskLimits {
            max_cancels_per_day: 2,
            ..RiskLimits::default()
        });
        assert!(r.check_cancel(now(), "SHFE.rb2601", 1).is_ok());
        assert!(r.check_cancel(now(), "SHFE.rb2601", 2).is_ok());
        assert!(r.check_cancel(now(), "SHFE.rb2601", 3).is_err());
    }

    #[test]
    fn per_second_order_rate_is_enforced() {
        let sp = spec();
        let mut r = RiskEngine::new(RiskLimits {
            max_orders_per_sec: 3,
            max_orders_per_day: 0,
            ..RiskLimits::default()
        });
        for _ in 0..3 {
            assert!(r.check(&req(1), &ctx(&sp)).is_ok());
        }
        assert_eq!(
            r.check(&req(1), &ctx(&sp)).unwrap_err().code,
            RiskRejectCode::OrderRateLimit
        );
        // 窗口滑出 1 秒后恢复额度。
        let mut later = ctx(&sp);
        later.now = now() + chrono::Duration::milliseconds(1_100);
        assert!(r.check(&req(1), &later).is_ok());
    }

    #[test]
    fn per_second_cancel_rate_is_enforced() {
        let mut r = RiskEngine::new(RiskLimits {
            max_cancels_per_sec: 2,
            max_cancels_per_day: 0,
            ..RiskLimits::default()
        });
        assert!(r.check_cancel(now(), "SHFE.rb2601", 1).is_ok());
        assert!(r.check_cancel(now(), "SHFE.rb2601", 2).is_ok());
        assert_eq!(
            r.check_cancel(now(), "SHFE.rb2601", 3).unwrap_err().code,
            RiskRejectCode::CancelRateLimit
        );
        let later = now() + chrono::Duration::milliseconds(1_100);
        assert!(r.check_cancel(later, "SHFE.rb2601", 4).is_ok());
    }

    #[test]
    fn halt_sources_are_independent() {
        let mut r = RiskEngine::new(RiskLimits::default());
        r.halt_with(HaltSource::Manual, "人工急停");
        r.halt_with(HaltSource::MarketData, "行情断流");
        // 两个来源同时生效，展示优先取优先级更高的 Manual。
        assert!(r.is_halted());
        assert!(r.is_halted_by(HaltSource::Manual));
        assert!(r.is_halted_by(HaltSource::MarketData));
        assert_eq!(r.halt_source(), Some(HaltSource::Manual));

        // 行情恢复不得连带解除人工急停。
        assert!(r.resume(HaltSource::MarketData));
        assert!(r.is_halted(), "人工急停仍应生效");
        assert_eq!(r.halt_source(), Some(HaltSource::Manual));

        assert!(r.resume(HaltSource::Manual));
        assert!(!r.is_halted());
        // 重复解除返回 false。
        assert!(!r.resume(HaltSource::Manual));
    }

    #[test]
    fn day_roll_resets_state() {
        let mut r = RiskEngine::new(RiskLimits::default());
        r.update_day_pnl(now().date(), Money::from_yuan(-99_999.0));
        assert!(r.is_halted());
        let next = now().date() + chrono::Duration::days(1);
        r.roll_day(next);
        assert!(!r.is_halted());
        assert_eq!(r.orders_today, 0);
    }

    #[test]
    fn audit_keeps_rejections() {
        let sp = spec();
        let mut r = RiskEngine::new(RiskLimits::default());
        let _ = r.check(&req(0), &ctx(&sp));
        assert_eq!(r.audit().len(), 1);
        assert!(!r.audit()[0].accepted);
    }

    #[test]
    fn stats_counts_orders_and_rejections() {
        let sp = spec();
        let mut r = RiskEngine::new(RiskLimits::default());
        for _ in 0..3 {
            assert!(r.check(&req(1), &ctx(&sp)).is_ok());
        }
        // 手数非法：计拒绝但不计报单。
        let _ = r.check(&req(0), &ctx(&sp));

        let stats = r.stats(now());
        assert_eq!(stats.orders_today, 3);
        assert_eq!(stats.rejected_today, 1);
        assert_eq!(stats.orders_last_min, 3);
        assert_eq!(stats.last_order_ts, Some(now()));

        // 61 秒后滑出分钟窗口，小时窗口仍保留（窗口保留 1 小时）。
        let later = now() + chrono::Duration::seconds(61);
        let stats = r.stats(later);
        assert_eq!(stats.orders_last_min, 0);
        assert_eq!(stats.orders_last_hour, 3);
    }

    #[test]
    fn order_warn_fires_once_per_day() {
        let sp = spec();
        let mut r = RiskEngine::new(RiskLimits {
            max_orders_per_day: 4,
            order_warn_pct: 0.5, // 预警线 = 2 笔
            max_orders_per_sec: 0,
            // 关掉重复报单监测：同一笔报单重复下达会另产生一条告警，干扰断言。
            dup_window_secs: 0,
            ..RiskLimits::default()
        });
        assert!(r.check(&req(1), &ctx(&sp)).is_ok());
        assert!(r.count_alerts().is_empty(), "第 1 笔未到预警线");
        assert!(r.check(&req(1), &ctx(&sp)).is_ok());
        assert_eq!(r.count_alerts().len(), 1);
        assert_eq!(r.count_alerts()[0].code, AlertCode::OrderCountWarning);

        // 同日继续下单不再重复告警。
        assert!(r.check(&req(1), &ctx(&sp)).is_ok());
        assert_eq!(r.count_alerts().len(), 1);

        // 跨日复位：计数清零后可再次预警。
        let next_day = now().date() + chrono::Duration::days(1);
        r.roll_day(next_day);
        assert_eq!(r.stats(now()).orders_today, 0);
        let mut c = ctx(&sp);
        c.now = next_day.and_hms_opt(10, 0, 0).unwrap();
        assert!(r.check(&req(1), &c).is_ok());
        assert!(r.check(&req(1), &c).is_ok());
        assert_eq!(r.count_alerts().len(), 2, "跨日后应重新预警一次");
    }

    #[test]
    fn cancel_warn_and_reject_counters() {
        let mut r = RiskEngine::new(RiskLimits {
            max_cancels_per_day: 2,
            cancel_warn_pct: 0.5, // 预警线 = 1 笔
            max_cancels_per_sec: 0,
            ..RiskLimits::default()
        });
        assert!(r.check_cancel(now(), "SHFE.rb2601", 1).is_ok());
        assert_eq!(r.count_alerts().len(), 1);
        assert_eq!(r.count_alerts()[0].code, AlertCode::CancelCountWarning);

        assert!(r.check_cancel(now(), "SHFE.rb2601", 2).is_ok());
        assert_eq!(
            r.check_cancel(now(), "SHFE.rb2601", 3).unwrap_err().code,
            RiskRejectCode::CancelRateLimit
        );

        let stats = r.stats(now());
        assert_eq!(stats.cancels_today, 2);
        assert_eq!(stats.cancel_rejected_today, 1);
        assert_eq!(stats.cancels_last_min, 2);
        assert_eq!(stats.last_cancel_ts, Some(now()));
    }

    #[test]
    fn duplicate_orders_are_counted_in_window() {
        let sp = spec();
        let mut r = RiskEngine::new(RiskLimits {
            dup_window_secs: 60,
            max_orders_per_sec: 0,
            ..RiskLimits::default()
        });
        // 第 1 笔不算重复；第 2 笔完全相同 → 计 1 并告警一次。
        assert!(r.check(&req(1), &ctx(&sp)).is_ok());
        assert_eq!(r.stats(now()).dup_orders_today, 0);
        assert!(r.check(&req(1), &ctx(&sp)).is_ok());
        assert_eq!(r.stats(now()).dup_orders_today, 1);
        assert_eq!(r.count_alerts().len(), 1);
        assert_eq!(r.count_alerts()[0].code, AlertCode::DuplicateOrderWarning);

        // 手数不同→指纹不同，不计重复。
        assert!(r.check(&req(2), &ctx(&sp)).is_ok());
        assert_eq!(r.stats(now()).dup_orders_today, 1);

        // 滑出窗口后同样的指令重新从第 1 笔算起。
        let later = now() + chrono::Duration::seconds(61);
        let mut c = ctx(&sp);
        c.now = later;
        assert!(r.check(&req(1), &c).is_ok());
        assert_eq!(r.stats(later).dup_orders_today, 1, "窗口已滑出");
    }

    #[test]
    fn duplicate_window_zero_disables_detection() {
        let sp = spec();
        let mut r = RiskEngine::new(RiskLimits {
            dup_window_secs: 0,
            max_orders_per_sec: 0,
            ..RiskLimits::default()
        });
        assert!(r.check(&req(1), &ctx(&sp)).is_ok());
        assert!(r.check(&req(1), &ctx(&sp)).is_ok());
        assert_eq!(r.stats(now()).dup_orders_today, 0, "关闭后不计重复");
        assert!(r.count_alerts().is_empty());
    }

    #[test]
    fn duplicate_cancels_are_counted_per_order_id() {
        let mut r = RiskEngine::new(RiskLimits {
            dup_window_secs: 60,
            max_cancels_per_sec: 0,
            max_cancels_per_day: 0,
            cancel_warn_pct: 0.0,
            ..RiskLimits::default()
        });
        assert!(r.check_cancel(now(), "SHFE.rb2601", 7).is_ok());
        assert_eq!(r.stats(now()).dup_cancels_today, 0);
        // 同一委托号重复提交撤单 → 计 1 并告警。
        assert!(r.check_cancel(now(), "SHFE.rb2601", 7).is_ok());
        assert_eq!(r.stats(now()).dup_cancels_today, 1);
        assert_eq!(r.count_alerts().len(), 1);
        // 另一委托号不算重复。
        assert!(r.check_cancel(now(), "SHFE.rb2601", 8).is_ok());
        assert_eq!(r.stats(now()).dup_cancels_today, 1);
    }

    #[test]
    fn combined_order_cancel_limit_is_enforced() {
        let sp = spec();
        let mut r = RiskEngine::new(RiskLimits {
            max_orders_per_day: 0,
            max_cancels_per_day: 0,
            max_requests_per_day: 2,
            total_warn_pct: 0.5, // 预警线 = 1 笔
            order_warn_pct: 0.0,
            cancel_warn_pct: 0.0,
            max_orders_per_sec: 0,
            max_cancels_per_sec: 0,
            dup_window_secs: 0,
            ..RiskLimits::default()
        });
        assert!(r.check(&req(1), &ctx(&sp)).is_ok());
        assert_eq!(r.stats(now()).requests_today, 1);
        assert_eq!(r.count_alerts().len(), 1);
        assert_eq!(r.count_alerts()[0].code, AlertCode::TotalCountWarning);

        assert!(r.check_cancel(now(), "SHFE.rb2601", 1).is_ok());
        assert_eq!(r.stats(now()).requests_today, 2);

        // 合计达到上限后，报单与撤单都被拒绝。
        let err = r.check(&req(1), &ctx(&sp)).unwrap_err();
        assert_eq!(err.code, RiskRejectCode::DailyRequestLimit);
        assert!(err.message.contains("报撤单合计 2 笔"), "{}", err.message);
        let err = r.check_cancel(now(), "SHFE.rb2601", 2).unwrap_err();
        assert_eq!(err.code, RiskRejectCode::DailyRequestLimit);
        assert_eq!(r.stats(now()).cancel_rejected_today, 1);
    }

    #[test]
    fn stats_group_orders_by_instrument() {
        let sp = spec();
        let mut r = RiskEngine::new(RiskLimits {
            max_orders_per_sec: 0,
            max_cancels_per_sec: 0,
            max_cancels_per_day: 0,
            dup_window_secs: 0,
            ..RiskLimits::default()
        });
        assert!(r.check(&req(1), &ctx(&sp)).is_ok());
        assert!(r.check(&req(1), &ctx(&sp)).is_ok());
        assert!(r.check_cancel(now(), "SHFE.rb2601", 1).is_ok());

        let stats = r.stats(now());
        assert_eq!(stats.by_instrument.len(), 1);
        assert_eq!(stats.by_instrument[0].instrument, "SHFE.rb2601");
        assert_eq!(stats.by_instrument[0].orders_today, 2);
        assert_eq!(stats.by_instrument[0].cancels_today, 1);
    }
}
