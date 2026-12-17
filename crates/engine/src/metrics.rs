//! 绩效指标：全部以「交易日」为频率计算，禁止用自然日。
//!
//! 夏普/索提诺按 252 个交易日年化；最大回撤与回撤持续期用逐 bar 权益曲线。

use chrono::{Datelike, NaiveDate};
use serde::{Deserialize, Serialize};
use yixin_core::{Money, Trade};

use crate::config::{DailyEquity, EquityPoint};

/// 单月收益。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ts_rs::TS)]
pub struct MonthlyReturn {
    /// `YYYY-MM`
    pub month: String,
    pub pnl: f64,
    pub return_pct: f64,
    pub equity_end: f64,
}

/// 按品种的绩效归因（回测多品种组合时逐成交累计）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ts_rs::TS)]
pub struct InstrumentAttribution {
    /// 完整合约标识（`交易所.合约`）。
    pub instrument: String,
    /// 已实现盈亏（元）。
    pub realized_pnl: f64,
    /// 手续费（元）。
    pub fees: f64,
    /// 平仓成交笔数。
    pub trade_count: usize,
    /// 胜率（%）。
    pub win_rate: f64,
    /// 盈利因子；无亏损笔时为正无穷。
    pub profit_factor: Option<f64>,
    /// 净贡献 = 已实现盈亏 − 手续费。
    pub net: f64,
    /// 占总净盈亏比例（%）；总净盈亏为 0 时为 0。
    pub contribution_pct: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ts_rs::TS)]
pub struct Metrics {
    pub total_return_pct: f64,
    pub annualized_return_pct: f64,
    pub max_drawdown_pct: f64,
    pub max_drawdown_amount: f64,
    pub max_drawdown_days: usize,
    pub sharpe: Option<f64>,
    pub sortino: Option<f64>,
    pub calmar: Option<f64>,
    pub win_rate_pct: f64,
    pub profit_factor: Option<f64>,
    pub trade_count: usize,
    pub win_count: usize,
    pub loss_count: usize,
    pub avg_win: f64,
    pub avg_loss: f64,
    pub max_single_loss: f64,
    pub commission_total: f64,
    pub slippage_total: f64,
    pub turnover: f64,
    /// 手续费 / 成交额（%）。
    pub fee_ratio_pct: f64,
    /// 滑点成本 / 成交额（%）。
    pub slippage_ratio_pct: f64,
    pub trading_days: usize,
    pub bars: usize,
    pub start: Option<NaiveDate>,
    pub end: Option<NaiveDate>,
    pub final_equity: f64,
    /// 平仓笔平均盈亏（元）。
    pub avg_trade_pnl: f64,
    /// 单笔最大盈利 / 最大亏损（元）。
    pub best_trade: f64,
    pub worst_trade: f64,
    /// 最长连续盈利 / 亏损笔数。
    pub max_consecutive_wins: usize,
    pub max_consecutive_losses: usize,
    /// 净收益 / 最大回撤金额。
    pub recovery_factor: Option<f64>,
    /// 平均盈利 / 平均亏损绝对值。
    pub payoff_ratio: Option<f64>,
    /// 平均保证金占用 / 权益（%）。
    pub exposure_pct: f64,
    /// 月度收益序列。
    pub monthly_returns: Vec<MonthlyReturn>,
    /// 分品种归因（单品种回测恰为一行；无成交时为空）。
    #[serde(default)]
    pub attribution: Vec<InstrumentAttribution>,
}

impl Metrics {
    pub fn compute(
        initial: Money,
        equity: &[EquityPoint],
        daily: &[DailyEquity],
        trades: &[Trade],
        commission: Money,
        slippage: Money,
        turnover: Money,
    ) -> Metrics {
        let mut m = Metrics::default();
        if equity.is_empty() {
            return m;
        }
        let initial_yuan = initial.yuan();
        let final_equity = equity.last().map(|p| p.equity).unwrap_or(initial_yuan);
        m.final_equity = final_equity;
        m.total_return_pct = if initial_yuan > 0.0 {
            (final_equity / initial_yuan - 1.0) * 100.0
        } else {
            0.0
        };
        m.bars = equity.len();
        m.start = equity.first().map(|p| p.trading_day);
        m.end = equity.last().map(|p| p.trading_day);
        m.trading_days = daily.len();

        // 最大回撤（逐 bar）
        let mut peak = initial_yuan.max(equity[0].equity);
        let mut peak_idx = 0usize;
        let mut max_dd = 0.0f64;
        let mut max_dd_amount = 0.0f64;
        let mut duration = 0usize;
        for (i, p) in equity.iter().enumerate() {
            if p.equity > peak {
                peak = p.equity;
                peak_idx = i;
            }
            let dd = if peak > 0.0 {
                (peak - p.equity) / peak
            } else {
                0.0
            };
            if dd > max_dd {
                max_dd = dd;
                max_dd_amount = peak - p.equity;
            }
            duration = duration.max(i - peak_idx);
        }
        m.max_drawdown_pct = max_dd * 100.0;
        m.max_drawdown_amount = max_dd_amount;
        m.max_drawdown_days = duration;

        // 年化
        if m.trading_days > 0 && initial_yuan > 0.0 && final_equity > 0.0 {
            let ratio = final_equity / initial_yuan;
            m.annualized_return_pct = (ratio.powf(252.0 / m.trading_days as f64) - 1.0) * 100.0;
        }

        // 日收益序列（跳过第一天：无可比基准）
        let mut returns = Vec::with_capacity(daily.len());
        let mut prev: Option<f64> = None;
        for d in daily {
            if let Some(p) = prev {
                if p > 0.0 {
                    returns.push(d.equity / p - 1.0);
                }
            }
            prev = Some(d.equity);
        }
        if returns.len() >= 2 {
            let mean = returns.iter().sum::<f64>() / returns.len() as f64;
            let var = returns.iter().map(|r| (r - mean).powi(2)).sum::<f64>()
                / (returns.len() - 1) as f64;
            let sd = var.sqrt();
            if sd > 0.0 {
                m.sharpe = Some(mean / sd * 252f64.sqrt());
            }
            let downside_var =
                returns.iter().map(|r| r.min(0.0).powi(2)).sum::<f64>() / returns.len() as f64;
            let downside = downside_var.sqrt();
            if downside > 0.0 {
                m.sortino = Some(mean / downside * 252f64.sqrt());
            }
        }
        if let (Some(ann), dd) = (Some(m.annualized_return_pct), m.max_drawdown_pct) {
            if dd > 0.0 {
                m.calmar = Some(ann / dd);
            }
        }

        // 交易统计：只统计平仓笔（开仓 realized_pnl 恒为 0）
        let closes: Vec<&Trade> = trades.iter().filter(|t| t.offset.is_close()).collect();
        m.trade_count = closes.len();
        let wins: Vec<f64> = closes
            .iter()
            .filter(|t| t.realized_pnl.cents() > 0)
            .map(|t| t.realized_pnl.yuan())
            .collect();
        let losses: Vec<f64> = closes
            .iter()
            .filter(|t| t.realized_pnl.cents() < 0)
            .map(|t| t.realized_pnl.yuan())
            .collect();
        m.win_count = wins.len();
        m.loss_count = losses.len();
        if !closes.is_empty() {
            m.win_rate_pct = wins.len() as f64 / closes.len() as f64 * 100.0;
        }
        if !wins.is_empty() {
            m.avg_win = wins.iter().sum::<f64>() / wins.len() as f64;
        }
        if !losses.is_empty() {
            m.avg_loss = losses.iter().sum::<f64>() / losses.len() as f64;
            m.max_single_loss = losses.iter().copied().fold(f64::INFINITY, f64::min);
        }
        let gross_win: f64 = wins.iter().sum();
        let gross_loss: f64 = losses.iter().sum::<f64>().abs();
        if gross_loss > 0.0 {
            m.profit_factor = Some(gross_win / gross_loss);
        } else if gross_win > 0.0 {
            m.profit_factor = Some(f64::INFINITY);
        }

        m.commission_total = commission.yuan();
        m.slippage_total = slippage.yuan();
        m.turnover = turnover.yuan();
        if turnover.cents() > 0 {
            m.fee_ratio_pct = commission.cents() as f64 / turnover.cents() as f64 * 100.0;
            m.slippage_ratio_pct = slippage.cents() as f64 / turnover.cents() as f64 * 100.0;
        }

        // 逐笔盈亏质量
        if !closes.is_empty() {
            let pnls: Vec<f64> = closes.iter().map(|t| t.realized_pnl.yuan()).collect();
            m.avg_trade_pnl = pnls.iter().sum::<f64>() / pnls.len() as f64;
            m.best_trade = pnls.iter().copied().fold(f64::MIN, f64::max);
            m.worst_trade = pnls.iter().copied().fold(f64::MAX, f64::min);
            let (mut win_streak, mut loss_streak) = (0usize, 0usize);
            for pnl in &pnls {
                if *pnl > 0.0 {
                    win_streak += 1;
                    loss_streak = 0;
                    m.max_consecutive_wins = m.max_consecutive_wins.max(win_streak);
                } else if *pnl < 0.0 {
                    loss_streak += 1;
                    win_streak = 0;
                    m.max_consecutive_losses = m.max_consecutive_losses.max(loss_streak);
                } else {
                    win_streak = 0;
                    loss_streak = 0;
                }
            }
        }
        if m.max_drawdown_amount > 0.0 {
            m.recovery_factor = Some((final_equity - initial_yuan) / m.max_drawdown_amount);
        }
        if m.avg_loss < 0.0 {
            m.payoff_ratio = Some(m.avg_win / m.avg_loss.abs());
        }

        // 平均保证金占用率
        let mut exposure_sum = 0.0;
        let mut exposure_n = 0usize;
        for p in equity {
            if p.equity > 0.0 {
                exposure_sum += p.margin / p.equity * 100.0;
                exposure_n += 1;
            }
        }
        if exposure_n > 0 {
            m.exposure_pct = exposure_sum / exposure_n as f64;
        }

        // 月度收益：以每月最后一个交易日权益为端点
        let mut month_start: Option<(i32, u32, f64)> = None;
        for d in daily {
            let key = (d.trading_day.year(), d.trading_day.month());
            match month_start {
                Some((y, mo, start_equity)) if (y, mo) == key => {
                    if let Some(last) = m.monthly_returns.last_mut() {
                        last.equity_end = d.equity;
                        last.pnl = d.equity - start_equity;
                        last.return_pct = if start_equity > 0.0 {
                            (d.equity / start_equity - 1.0) * 100.0
                        } else {
                            0.0
                        };
                    }
                }
                _ => {
                    month_start = Some((key.0, key.1, d.equity));
                    m.monthly_returns.push(MonthlyReturn {
                        month: format!("{:04}-{:02}", key.0, key.1),
                        pnl: 0.0,
                        return_pct: 0.0,
                        equity_end: d.equity,
                    });
                }
            }
        }
        m.attribution = attribution_of(trades);
        m
    }
}

/// 按品种聚合成交：已实现盈亏、手续费、平仓笔数与胜率。
///
/// 开仓成交的 `realized_pnl` 恒为 0，这里对它同样累加手续费，
/// 保证「分品种手续费合计」与全局成本一致；笔数口径只数平仓笔，
/// 与 [`Metrics::trade_count`] 对齐，避免开平各算一次造成翻倍。
fn attribution_of(trades: &[Trade]) -> Vec<InstrumentAttribution> {
    struct Acc {
        realized: f64,
        fees: f64,
        closes: usize,
        wins: usize,
        gross_win: f64,
        gross_loss: f64,
    }
    let mut by_symbol: std::collections::HashMap<String, Acc> = std::collections::HashMap::new();
    for t in trades {
        let acc = by_symbol.entry(t.instrument.to_string()).or_insert(Acc {
            realized: 0.0,
            fees: 0.0,
            closes: 0,
            wins: 0,
            gross_win: 0.0,
            gross_loss: 0.0,
        });
        acc.realized += t.realized_pnl.yuan();
        acc.fees += t.commission.yuan();
        if t.offset.is_close() {
            acc.closes += 1;
            let pnl = t.realized_pnl.yuan();
            if pnl > 0.0 {
                acc.wins += 1;
                acc.gross_win += pnl;
            } else if pnl < 0.0 {
                acc.gross_loss += -pnl;
            }
        }
    }
    let total_net: f64 = by_symbol.values().map(|a| a.realized - a.fees).sum();
    let mut out: Vec<InstrumentAttribution> = by_symbol
        .into_iter()
        .map(|(symbol, a)| {
            let net = a.realized - a.fees;
            let profit_factor = if a.gross_loss > 0.0 {
                Some(a.gross_win / a.gross_loss)
            } else if a.gross_win > 0.0 {
                Some(f64::INFINITY)
            } else {
                None
            };
            InstrumentAttribution {
                instrument: symbol,
                realized_pnl: a.realized,
                fees: a.fees,
                trade_count: a.closes,
                win_rate: if a.closes > 0 {
                    a.wins as f64 / a.closes as f64 * 100.0
                } else {
                    0.0
                },
                profit_factor,
                net,
                contribution_pct: if total_net.abs() > f64::EPSILON {
                    net / total_net * 100.0
                } else {
                    0.0
                },
            }
        })
        .collect();
    // 净贡献降序：一眼看出谁赚钱谁拖后腿。
    out.sort_by(|a, b| b.net.total_cmp(&a.net));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    fn eq(day: u32, equity: f64) -> EquityPoint {
        EquityPoint {
            dt: NaiveDate::from_ymd_opt(2026, 11, day)
                .unwrap()
                .and_hms_opt(15, 0, 0)
                .unwrap(),
            trading_day: NaiveDate::from_ymd_opt(2026, 11, day).unwrap(),
            equity,
            balance: equity,
            unrealized: 0.0,
            margin: 0.0,
            available: equity,
        }
    }

    fn daily(day: u32, equity: f64) -> DailyEquity {
        DailyEquity {
            trading_day: NaiveDate::from_ymd_opt(2026, 11, day).unwrap(),
            equity,
            pnl: 0.0,
            commission: 0.0,
            trade_count: 0,
        }
    }

    #[test]
    fn drawdown_is_measured_from_peak() {
        let points = vec![eq(10, 100.0), eq(11, 120.0), eq(12, 90.0), eq(13, 110.0)];
        let m = Metrics::compute(
            Money::from_yuan(100.0),
            &points,
            &[
                daily(10, 100.0),
                daily(11, 120.0),
                daily(12, 90.0),
                daily(13, 110.0),
            ],
            &[],
            Money::ZERO,
            Money::ZERO,
            Money::ZERO,
        );
        assert!((m.max_drawdown_pct - 25.0).abs() < 1e-9);
        assert!((m.max_drawdown_amount - 30.0).abs() < 1e-9);
        assert!((m.total_return_pct - 10.0).abs() < 1e-9);
        assert_eq!(m.max_drawdown_days, 2);
    }

    #[test]
    fn empty_equity_is_zeroed() {
        let m = Metrics::compute(
            Money::from_yuan(100.0),
            &[],
            &[],
            &[],
            Money::ZERO,
            Money::ZERO,
            Money::ZERO,
        );
        assert_eq!(m.total_return_pct, 0.0);
        assert_eq!(m.bars, 0);
    }

    #[test]
    fn monthly_returns_are_grouped() {
        let points = vec![eq(10, 100.0), eq(11, 110.0), eq(12, 120.0)];
        let m = Metrics::compute(
            Money::from_yuan(100.0),
            &points,
            &[daily(10, 100.0), daily(11, 110.0), daily(12, 120.0)],
            &[],
            Money::ZERO,
            Money::ZERO,
            Money::ZERO,
        );
        assert_eq!(m.monthly_returns.len(), 1);
        assert_eq!(m.monthly_returns[0].month, "2026-11");
        assert!((m.monthly_returns[0].return_pct - 20.0).abs() < 1e-9);
        assert!((m.monthly_returns[0].pnl - 20.0).abs() < 1e-9);
    }

    #[test]
    fn sharpe_none_for_flat_curve() {
        let points = vec![eq(10, 100.0), eq(11, 100.0), eq(12, 100.0)];
        let m = Metrics::compute(
            Money::from_yuan(100.0),
            &points,
            &[daily(10, 100.0), daily(11, 100.0), daily(12, 100.0)],
            &[],
            Money::ZERO,
            Money::ZERO,
            Money::ZERO,
        );
        assert!(m.sharpe.is_none());
        assert_eq!(m.calmar, None);
    }

    fn trade(inst: &str, offset: yixin_core::Offset, pnl: f64, fee: f64) -> Trade {
        let d = NaiveDate::from_ymd_opt(2026, 11, 10).unwrap();
        Trade {
            id: format!("{inst}-{offset:?}-{pnl}"),
            order_id: 1,
            instrument: inst.parse().unwrap(),
            trading_day: d,
            direction: yixin_core::Direction::Buy,
            offset,
            price: yixin_core::Price(3000),
            qty: 1,
            ts: d.and_hms_opt(9, 0, 0).unwrap(),
            commission: Money::from_yuan(fee),
            realized_pnl: Money::from_yuan(pnl),
            combo: None,
            account: String::new(),
            order_ref: String::new(),
        }
    }

    #[test]
    fn attribution_groups_by_instrument_and_sums_to_total() {
        use yixin_core::Offset;
        let trades = vec![
            trade("rb2601", Offset::Open, 0.0, 3.0),
            trade("rb2601", Offset::Close, 200.0, 9.0),
            trade("au2601", Offset::Open, 0.0, 5.0),
            trade("au2601", Offset::Close, -50.0, 7.0),
        ];
        let m = Metrics::compute(
            Money::from_yuan(1_000_000.0),
            &vec![eq(10, 1_000_000.0)],
            &[daily(10, 1_000_000.0)],
            &trades,
            Money::from_yuan(24.0),
            Money::ZERO,
            Money::ZERO,
        );
        assert_eq!(m.attribution.len(), 2, "两个品种各一行");
        let rb = m
            .attribution
            .iter()
            .find(|a| a.instrument == "SHFE.rb2601")
            .unwrap();
        assert_eq!(rb.realized_pnl, 200.0);
        assert_eq!(rb.fees, 12.0);
        assert_eq!(rb.trade_count, 1, "只数平仓笔");
        assert_eq!(rb.win_rate, 100.0);
        assert_eq!(rb.net, 188.0);
        let au = m
            .attribution
            .iter()
            .find(|a| a.instrument == "SHFE.au2601")
            .unwrap();
        assert_eq!(au.realized_pnl, -50.0);
        assert_eq!(au.fees, 12.0);
        assert_eq!(au.win_rate, 0.0);
        // 两品种手续费之和等于全局成本（开平双边都计）。
        let fees: f64 = m.attribution.iter().map(|a| a.fees).sum();
        assert!((fees - m.commission_total).abs() < 1e-9);
        // 净贡献之和归零（正负抵消）。
        let net: f64 = m.attribution.iter().map(|a| a.net).sum();
        assert!((net - (200.0 - 50.0 - 24.0)).abs() < 1e-9);
    }
}
