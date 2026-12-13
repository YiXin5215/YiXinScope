//! 独立实时风控监控。
//!
//! 与策略代码、下单校验完全解耦：按账户快照周期评估「保证金占用率 / 总名义
//! 敞口 / 品种集中度 / 日内亏损」，产生分级告警；危险级别可让引擎停止开仓。
//!
//! 告警按 `AlertCode` 去重并带冷却时间，避免同一风险每根 bar 刷屏。

use std::collections::HashMap;

use chrono::{Duration, NaiveDateTime};
use serde::{Deserialize, Serialize};
use ts_rs::TS;
use yixin_core::{Account, InstrumentId, Money, Position, Price, SpecSource};

/// 告警级别。`Critical` 表示应立即人工介入。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AlertLevel {
    Info,
    Warning,
    Critical,
}

/// 告警类型（同时用于冷却去重的键）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AlertCode {
    MarginUsageWarning,
    MarginUsageCritical,
    DailyLossWarning,
    GrossExposureHigh,
    ProductConcentrationHigh,
    /// 当日报单笔数达到预警线（不拦截，仅是提示）。
    OrderCountWarning,
    /// 当日撤单笔数达到预警线。
    CancelCountWarning,
    /// 当日「报单 + 撤单」合计笔数达到预警线。
    TotalCountWarning,
    /// 窗口内出现完全相同的报单/撤单指令（重复报单监测）。
    DuplicateOrderWarning,
    /// 单板块保证金占比过高（风险未分散）。
    SectorConcentrationHigh,
    /// 组内保证金占用超过预算（组合风控，命中后停止开仓）。
    GroupMarginHigh,
    /// 组内名义敞口超过预算。
    GroupExposureHigh,
}

/// 一条风控告警。
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct RiskAlert {
    pub ts: NaiveDateTime,
    pub level: AlertLevel,
    pub code: AlertCode,
    pub message: String,
}

/// 实时风控监控阈值（全部可在 `config/app.toml` 的 `[monitor]` 段覆盖）。
///
/// `deny_unknown_fields`：拼错的键必须报错，不能静默沿用默认值。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct MonitorLimits {
    /// 总开关；关闭后不产生任何告警，也不触发停止开仓。
    pub enabled: bool,
    /// 保证金占用率预警阈值（0~1，如 0.6 = 60%）。
    pub margin_usage_warn_pct: f64,
    /// 保证金占用率危险阈值；触发后停止开仓。
    pub margin_usage_critical_pct: f64,
    /// 日内亏损预警比例（相对 `risk.max_daily_loss`，如 0.5 = 用到一半时预警）。
    pub daily_loss_warn_pct: f64,
    /// 总名义敞口 / 权益 的上限倍数；<= 0 关闭。
    pub max_gross_leverage: f64,
    /// 单品种保证金占比上限（0~1）；<= 0 关闭。
    pub max_product_margin_pct: f64,
    /// 单板块保证金占比上限（0~1）；<= 0 关闭。
    #[serde(default)]
    pub max_sector_margin_pct: f64,
    /// 同类型告警的去重冷却（秒）。
    pub cooldown_secs: i64,
}

impl MonitorLimits {
    /// 校验阈值合法性：`NaN`/负数比例会让告警判据恒为假，等于关掉监控。
    pub fn validate(&self) -> Result<(), String> {
        for (name, pct) in [
            ("monitor.margin_usage_warn_pct", self.margin_usage_warn_pct),
            (
                "monitor.margin_usage_critical_pct",
                self.margin_usage_critical_pct,
            ),
            ("monitor.daily_loss_warn_pct", self.daily_loss_warn_pct),
        ] {
            if !pct.is_finite() || !(0.0..=1.0).contains(&pct) {
                return Err(format!("{name} 必须是 0~1 之间的有限数，当前 {pct}"));
            }
        }
        for (name, v) in [
            ("monitor.max_gross_leverage", self.max_gross_leverage),
            (
                "monitor.max_product_margin_pct",
                self.max_product_margin_pct,
            ),
            ("monitor.max_sector_margin_pct", self.max_sector_margin_pct),
        ] {
            if !v.is_finite() || v < 0.0 {
                return Err(format!("{name} 必须是有限的非负数，当前 {v}"));
            }
        }
        if self.enabled && self.margin_usage_warn_pct > self.margin_usage_critical_pct {
            return Err(format!(
                "monitor.margin_usage_warn_pct（{}）不能大于 margin_usage_critical_pct（{}），否则预警永远不会先于危险阈值触发",
                self.margin_usage_warn_pct, self.margin_usage_critical_pct
            ));
        }
        if self.cooldown_secs < 0 {
            return Err(format!(
                "monitor.cooldown_secs 不能为负数，当前 {}",
                self.cooldown_secs
            ));
        }
        Ok(())
    }
}

impl Default for MonitorLimits {
    fn default() -> Self {
        MonitorLimits {
            enabled: true,
            margin_usage_warn_pct: 0.60,
            margin_usage_critical_pct: 0.85,
            daily_loss_warn_pct: 0.50,
            max_gross_leverage: 8.0,
            max_product_margin_pct: 0.50,
            max_sector_margin_pct: 0.0,
            cooldown_secs: 300,
        }
    }
}

/// 组合预算组：一组实例共享名义敞口/保证金预算。
///
/// 成员合约以产品级前缀匹配（`SHFE.rb` 命中 `rb2601`），空列表表示由实例
/// 自行登记（引擎侧未提供成员时不参与组级评估）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, TS)]
#[serde(default, deny_unknown_fields)]
pub struct GroupBudget {
    pub name: String,
    pub instruments: Vec<String>,
    /// 组内保证金 / 权益 上限（0~1，<= 0 关闭）。
    pub max_margin_pct: f64,
    /// 组内名义敞口 / 权益 上限倍数（<= 0 关闭）。
    pub max_gross_leverage: f64,
}

/// 组内实时敞口（由引擎按持仓聚合后交给监控器评估）。
#[derive(Debug, Clone, PartialEq)]
pub struct GroupExposure {
    pub name: String,
    pub margin: f64,
    pub notional: f64,
    pub max_margin_pct: f64,
    pub max_gross_leverage: f64,
}

/// 一次评估所需的实时快照，由引擎提供。
pub struct MonitorInput<'a> {
    pub now: NaiveDateTime,
    pub account: Account,
    pub positions: &'a [Position],
    pub last_prices: &'a HashMap<InstrumentId, Price>,
    pub specs: &'a dyn SpecSource,
    pub day_pnl: Money,
    /// 日内亏损上限（元），与 `RiskLimits::max_daily_loss` 同源。
    pub daily_loss_limit: Money,
    /// 按板块聚合的保证金占用 `(板块名, 保证金)`；空表示未提供板块映射。
    pub sector_margin: &'a [(String, Money)],
}

/// 风控告警监控器，持有阈值、去重状态与告警历史。
pub struct RiskMonitor {
    limits: MonitorLimits,
    last_fired: HashMap<AlertCode, NaiveDateTime>,
    alerts: Vec<RiskAlert>,
}

impl RiskMonitor {
    pub fn new(limits: MonitorLimits) -> Self {
        RiskMonitor {
            limits,
            last_fired: HashMap::new(),
            alerts: Vec::new(),
        }
    }

    pub fn limits(&self) -> &MonitorLimits {
        &self.limits
    }

    /// 告警历史（新的在后，最多 200 条）。
    pub fn alerts(&self) -> &[RiskAlert] {
        &self.alerts
    }

    /// 评估一次，返回本次新产生的告警（受冷却限制）。
    pub fn evaluate(&mut self, input: &MonitorInput<'_>) -> Vec<RiskAlert> {
        let mut fired = Vec::new();
        if !self.limits.enabled {
            return fired;
        }

        let equity = input.account.equity.yuan();
        let margin = input.account.margin.yuan();

        // 保证金占用率：最直接的资金安全指标。
        if equity > 0.0 && margin > 0.0 {
            let usage = margin / equity;
            let critical = self.limits.margin_usage_critical_pct;
            let warn = self.limits.margin_usage_warn_pct;
            if critical > 0.0 && usage >= critical {
                self.push(
                    &mut fired,
                    AlertLevel::Critical,
                    AlertCode::MarginUsageCritical,
                    input.now,
                    format!(
                        "保证金占用率 {:.1}% 达到危险阈值 {:.0}%，已停止开仓",
                        usage * 100.0,
                        critical * 100.0
                    ),
                );
            } else if warn > 0.0 && usage >= warn {
                self.push(
                    &mut fired,
                    AlertLevel::Warning,
                    AlertCode::MarginUsageWarning,
                    input.now,
                    format!(
                        "保证金占用率 {:.1}% 超过预警阈值 {:.0}%",
                        usage * 100.0,
                        warn * 100.0
                    ),
                );
            }
        }

        // 日内亏损预警：真正熔断由 RiskEngine 负责，这里提前半程提醒。
        let loss_limit = input.daily_loss_limit.yuan();
        if loss_limit > 0.0 && self.limits.daily_loss_warn_pct > 0.0 {
            let loss = -input.day_pnl.yuan();
            if loss > 0.0 && loss >= loss_limit * self.limits.daily_loss_warn_pct {
                self.push(
                    &mut fired,
                    AlertLevel::Warning,
                    AlertCode::DailyLossWarning,
                    input.now,
                    format!(
                        "日内亏损 {loss:.2} 元已达上限 {loss_limit:.2} 元的 {:.0}%",
                        loss / loss_limit * 100.0
                    ),
                );
            }
        }

        // 总名义敞口 / 权益：衡量杠杆是否过高。
        if self.limits.max_gross_leverage > 0.0 && equity > 0.0 {
            let mut notional = 0.0;
            for pos in input.positions {
                let Some(price) = input.last_prices.get(&pos.instrument) else {
                    continue;
                };
                let Some(spec) = input.specs.spec(&pos.instrument) else {
                    continue;
                };
                // 期权按标的期货名义价值计量敞口，避免权利金低估卖方风险。
                let unit = match &spec.option {
                    Some(opt) => {
                        let underlying = input
                            .last_prices
                            .get(&opt.underlying)
                            .and_then(|p| {
                                input
                                    .specs
                                    .spec(&opt.underlying)
                                    .map(|us| p.to_f64(us.tick_size))
                            })
                            .unwrap_or(opt.strike_price);
                        underlying * spec.multiplier as f64
                    }
                    None => price.to_f64(spec.tick_size) * spec.multiplier as f64,
                };
                notional += unit * pos.qty() as f64;
            }
            let leverage = notional / equity;
            if leverage >= self.limits.max_gross_leverage {
                self.push(
                    &mut fired,
                    AlertLevel::Warning,
                    AlertCode::GrossExposureHigh,
                    input.now,
                    format!(
                        "总名义敞口为权益的 {leverage:.1} 倍，超过上限 {:.1} 倍",
                        self.limits.max_gross_leverage
                    ),
                );
            }
        }

        // 品种集中度：单一品种保证金占比过高意味着风险没有分散。
        if self.limits.max_product_margin_pct > 0.0 {
            let total_margin: f64 = input.positions.iter().map(|p| p.margin.yuan().abs()).sum();
            if total_margin > 0.0 {
                let mut by_product: HashMap<String, f64> = HashMap::new();
                for pos in input.positions {
                    *by_product.entry(pos.instrument.product()).or_insert(0.0) +=
                        pos.margin.yuan().abs();
                }
                if let Some((product, product_margin)) =
                    by_product.into_iter().max_by(|a, b| a.1.total_cmp(&b.1))
                {
                    let share = product_margin / total_margin;
                    if share >= self.limits.max_product_margin_pct {
                        self.push(
                            &mut fired,
                            AlertLevel::Warning,
                            AlertCode::ProductConcentrationHigh,
                            input.now,
                            format!(
                                "品种 {product} 保证金占比 {:.0}%，超过上限 {:.0}%",
                                share * 100.0,
                                self.limits.max_product_margin_pct * 100.0
                            ),
                        );
                    }
                }
            }
        }

        // 板块集中度：同一板块的多品种合计保证金占比过高。
        if self.limits.max_sector_margin_pct > 0.0 && !input.sector_margin.is_empty() {
            let total: f64 = input
                .sector_margin
                .iter()
                .map(|(_, m)| m.yuan().abs())
                .sum();
            if total > 0.0 {
                if let Some((sector, margin)) = input
                    .sector_margin
                    .iter()
                    .max_by(|a, b| a.1.yuan().abs().total_cmp(&b.1.yuan().abs()))
                {
                    let share = margin.yuan().abs() / total;
                    if share >= self.limits.max_sector_margin_pct {
                        self.push(
                            &mut fired,
                            AlertLevel::Warning,
                            AlertCode::SectorConcentrationHigh,
                            input.now,
                            format!(
                                "板块 {sector} 保证金占比 {:.0}%，超过上限 {:.0}%",
                                share * 100.0,
                                self.limits.max_sector_margin_pct * 100.0
                            ),
                        );
                    }
                }
            }
        }

        for alert in &fired {
            self.alerts.push(alert.clone());
        }
        if self.alerts.len() > 200 {
            let excess = self.alerts.len() - 200;
            self.alerts.drain(0..excess);
        }
        fired
    }

    /// 组级评估：一组实例共享名义敞口/保证金预算，超限产生组级告警。
    ///
    /// 组内保证金超限记为 Critical（引擎据此停止开仓）；名义敞口超限为 Warning。
    /// 与账户级评估共用同一套冷却去重。
    pub fn evaluate_groups(
        &mut self,
        now: NaiveDateTime,
        equity: f64,
        groups: &[GroupExposure],
    ) -> Vec<RiskAlert> {
        let mut fired = Vec::new();
        if !self.limits.enabled || equity <= 0.0 {
            return fired;
        }
        for g in groups {
            if g.max_margin_pct > 0.0 {
                let usage = g.margin / equity;
                if usage >= g.max_margin_pct {
                    self.push(
                        &mut fired,
                        AlertLevel::Critical,
                        AlertCode::GroupMarginHigh,
                        now,
                        format!(
                            "组合「{}」保证金占用 {:.1}% 超过预算 {:.0}%，已停止开仓",
                            g.name,
                            usage * 100.0,
                            g.max_margin_pct * 100.0
                        ),
                    );
                }
            }
            if g.max_gross_leverage > 0.0 {
                let leverage = g.notional / equity;
                if leverage >= g.max_gross_leverage {
                    self.push(
                        &mut fired,
                        AlertLevel::Warning,
                        AlertCode::GroupExposureHigh,
                        now,
                        format!(
                            "组合「{}」名义敞口为权益的 {:.1} 倍，超过预算 {:.1} 倍",
                            g.name, leverage, g.max_gross_leverage
                        ),
                    );
                }
            }
        }
        for alert in &fired {
            self.alerts.push(alert.clone());
        }
        if self.alerts.len() > 200 {
            let excess = self.alerts.len() - 200;
            self.alerts.drain(0..excess);
        }
        fired
    }

    /// 本次评估是否出现组级预算越界（供引擎停止开仓）。
    pub fn has_group_breach(alerts: &[RiskAlert]) -> bool {
        alerts.iter().any(|a| {
            matches!(
                a.code,
                AlertCode::GroupMarginHigh | AlertCode::GroupExposureHigh
            )
        })
    }

    /// 本次评估是否出现危险级保证金属性告警（供引擎停止开仓）。
    pub fn has_margin_critical(alerts: &[RiskAlert]) -> bool {
        alerts
            .iter()
            .any(|a| a.code == AlertCode::MarginUsageCritical)
    }

    fn push(
        &mut self,
        out: &mut Vec<RiskAlert>,
        level: AlertLevel,
        code: AlertCode,
        now: NaiveDateTime,
        message: String,
    ) {
        if let Some(last) = self.last_fired.get(&code) {
            let cooldown = Duration::seconds(self.limits.cooldown_secs.max(0));
            if now.signed_duration_since(*last) < cooldown {
                return;
            }
        }
        self.last_fired.insert(code, now);
        out.push(RiskAlert {
            ts: now,
            level,
            code,
            message,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yixin_core::{CommissionRate, InstrumentSpec, Side};

    fn now() -> NaiveDateTime {
        chrono::NaiveDate::from_ymd_opt(2026, 11, 17)
            .unwrap()
            .and_hms_opt(10, 0, 0)
            .unwrap()
    }

    fn spec() -> InstrumentSpec {
        InstrumentSpec {
            id: InstrumentId::new("SHFE", "rb"),
            name: "螺纹钢".into(),
            tick_size: 1.0,
            multiplier: 10,
            margin_rate: 0.1,
            commission_open: CommissionRate::Ratio(0.0001),
            commission_close: CommissionRate::Ratio(0.0001),
            commission_close_today: None,
            session: vec![],
            price_limit_pct: 0.07,
            option: None,
        }
    }

    struct Specs(InstrumentSpec);

    impl SpecSource for Specs {
        fn spec(&self, id: &InstrumentId) -> Option<InstrumentSpec> {
            (id.product() == self.0.id.product()).then(|| self.0.clone())
        }
    }

    fn account(balance: f64, margin: f64) -> Account {
        let mut a = Account::new(Money::from_yuan(balance));
        a.margin = Money::from_yuan(margin);
        a.recompute_equity();
        a
    }

    fn position(qty: i64, margin: f64) -> Position {
        let mut p = Position::new("SHFE.rb2601".parse().unwrap(), Side::Long);
        p.today_qty = qty;
        p.avg_price = 3000.0;
        p.margin = Money::from_yuan(margin);
        p
    }

    fn input<'a>(
        specs: &'a Specs,
        account: Account,
        positions: &'a [Position],
        prices: &'a HashMap<InstrumentId, Price>,
        day_pnl: f64,
    ) -> MonitorInput<'a> {
        MonitorInput {
            now: now(),
            account,
            positions,
            last_prices: prices,
            specs,
            day_pnl: Money::from_yuan(day_pnl),
            daily_loss_limit: Money::from_yuan(50_000.0),
            sector_margin: &[],
        }
    }

    #[test]
    fn sector_concentration_warns_and_resets_next_day() {
        let specs = Specs(spec());
        let positions: Vec<Position> = Vec::new();
        let prices = HashMap::new();
        let sectors = vec![
            ("黑色系".to_string(), Money::from_yuan(80_000.0)),
            ("有色".to_string(), Money::from_yuan(20_000.0)),
        ];
        let mut m = RiskMonitor::new(MonitorLimits {
            margin_usage_warn_pct: 0.0,
            margin_usage_critical_pct: 0.0,
            max_gross_leverage: 0.0,
            max_product_margin_pct: 0.0,
            max_sector_margin_pct: 0.6,
            ..MonitorLimits::default()
        });
        let input = MonitorInput {
            now: now(),
            account: account(200_000.0, 100_000.0),
            positions: &positions,
            last_prices: &prices,
            specs: &specs,
            day_pnl: Money::ZERO,
            daily_loss_limit: Money::from_yuan(50_000.0),
            sector_margin: &sectors,
        };
        let alerts = m.evaluate(&input);
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].code, AlertCode::SectorConcentrationHigh);
        // 冷却期内不重复。
        assert!(m.evaluate(&input).is_empty());
        // 跨日冷却复位后可再次告警。
        let next = input.now + Duration::days(1);
        let input = MonitorInput { now: next, ..input };
        assert_eq!(m.evaluate(&input).len(), 1);
    }

    #[test]
    fn margin_usage_warning_and_critical() {
        let specs = Specs(spec());
        let positions: Vec<Position> = Vec::new();
        let prices = HashMap::new();

        let mut m = RiskMonitor::new(MonitorLimits::default());
        let warn = m.evaluate(&input(
            &specs,
            account(100_000.0, 65_000.0),
            &positions,
            &prices,
            0.0,
        ));
        assert_eq!(warn.len(), 1);
        assert_eq!(warn[0].code, AlertCode::MarginUsageWarning);
        assert_eq!(warn[0].level, AlertLevel::Warning);

        let mut m = RiskMonitor::new(MonitorLimits::default());
        let crit = m.evaluate(&input(
            &specs,
            account(100_000.0, 90_000.0),
            &positions,
            &prices,
            0.0,
        ));
        assert_eq!(crit.len(), 1);
        assert_eq!(crit[0].code, AlertCode::MarginUsageCritical);
        assert!(RiskMonitor::has_margin_critical(&crit));
    }

    #[test]
    fn same_alert_is_cooled_down() {
        let specs = Specs(spec());
        let positions: Vec<Position> = Vec::new();
        let prices = HashMap::new();
        let mut m = RiskMonitor::new(MonitorLimits::default());

        let first = m.evaluate(&input(
            &specs,
            account(100_000.0, 65_000.0),
            &positions,
            &prices,
            0.0,
        ));
        assert_eq!(first.len(), 1);

        // 冷却期内不重复告警。
        let second = m.evaluate(&input(
            &specs,
            account(100_000.0, 66_000.0),
            &positions,
            &prices,
            0.0,
        ));
        assert!(second.is_empty());
        assert_eq!(m.alerts().len(), 1);
    }

    #[test]
    fn gross_leverage_and_daily_loss() {
        let specs = Specs(spec());
        let positions = vec![position(100, 20_000.0)];
        let mut prices = HashMap::new();
        prices.insert("SHFE.rb2601".parse().unwrap(), Price(4000));

        let mut m = RiskMonitor::new(MonitorLimits {
            margin_usage_warn_pct: 0.0,
            margin_usage_critical_pct: 0.0,
            max_gross_leverage: 5.0,
            max_product_margin_pct: 0.0,
            ..MonitorLimits::default()
        });
        // 名义敞口 = 4000 * 10 * 100 = 4,000,000，权益 500,000 => 8 倍
        let alerts = m.evaluate(&input(
            &specs,
            account(500_000.0, 20_000.0),
            &positions,
            &prices,
            -30_000.0,
        ));
        assert!(
            alerts
                .iter()
                .any(|a| a.code == AlertCode::GrossExposureHigh)
        );
        assert!(alerts.iter().any(|a| a.code == AlertCode::DailyLossWarning));
    }

    #[test]
    fn product_concentration_alerts() {
        let specs = Specs(spec());
        let positions = vec![position(10, 40_000.0)];
        let mut prices = HashMap::new();
        prices.insert("SHFE.rb2601".parse().unwrap(), Price(3000));

        let mut m = RiskMonitor::new(MonitorLimits {
            margin_usage_warn_pct: 0.0,
            margin_usage_critical_pct: 0.0,
            max_gross_leverage: 0.0,
            max_product_margin_pct: 0.5,
            ..MonitorLimits::default()
        });
        let alerts = m.evaluate(&input(
            &specs,
            account(200_000.0, 40_000.0),
            &positions,
            &prices,
            0.0,
        ));
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].code, AlertCode::ProductConcentrationHigh);
    }

    #[test]
    fn disabled_monitor_is_silent() {
        let specs = Specs(spec());
        let positions: Vec<Position> = Vec::new();
        let prices = HashMap::new();
        let mut m = RiskMonitor::new(MonitorLimits {
            enabled: false,
            ..MonitorLimits::default()
        });
        assert!(
            m.evaluate(&input(
                &specs,
                account(100_000.0, 90_000.0),
                &positions,
                &prices,
                -99_000.0,
            ))
            .is_empty()
        );
    }

    #[test]
    fn group_budget_alerts_margin_and_leverage() {
        let mut m = RiskMonitor::new(MonitorLimits::default());
        let group = GroupExposure {
            name: "黑色系".into(),
            margin: 90_000.0,
            notional: 2_000_000.0,
            max_margin_pct: 0.6,
            max_gross_leverage: 10.0,
        };
        // 保证金占比 90% > 60% → Critical；名义 20 倍 > 10 倍 → Warning。
        let alerts = m.evaluate_groups(now(), 100_000.0, std::slice::from_ref(&group));
        assert!(alerts.iter().any(|a| a.code == AlertCode::GroupMarginHigh));
        assert!(
            alerts
                .iter()
                .any(|a| a.code == AlertCode::GroupExposureHigh)
        );
        assert!(RiskMonitor::has_group_breach(&alerts));
        // 冷却期内不重复。
        assert!(
            m.evaluate_groups(now() + Duration::seconds(1), 100_000.0, &[group])
                .is_empty()
        );
    }

    #[test]
    fn group_budget_disabled_or_nonpositive_equity_is_silent() {
        let mut m = RiskMonitor::new(MonitorLimits {
            enabled: false,
            ..MonitorLimits::default()
        });
        let group = GroupExposure {
            name: "黑色系".into(),
            margin: 90_000.0,
            notional: 2_000_000.0,
            max_margin_pct: 0.6,
            max_gross_leverage: 10.0,
        };
        assert!(
            m.evaluate_groups(now(), 100_000.0, &[group.clone()])
                .is_empty()
        );
        let mut m = RiskMonitor::new(MonitorLimits::default());
        assert!(m.evaluate_groups(now(), 0.0, &[group]).is_empty());
    }
}
