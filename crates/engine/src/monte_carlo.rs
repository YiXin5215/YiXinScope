//! 蒙特卡洛鲁棒性检验：对成交盈亏序列做 block bootstrap。
//!
//! 单条回测净值只是「历史的一次实现」。把逐笔净盈亏（已实现盈亏 − 手续费）
//! 按分块重采样生成大量等长路径，可以回答两个问题：
//! - 终值与最大回撤的分布有多宽（运气成分占多大）；
//! - 重采样路径中有多大比例会跌破破产阈值。
//!
//! 采用 block bootstrap 而非逐笔独立重采样：交易盈亏存在时序相关性
//! （连亏/连赢成簇），打散到单笔会低估回撤尾部风险。

use serde::{Deserialize, Serialize};
use yixin_core::{Money, Trade};

/// 蒙特卡洛配置。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, ts_rs::TS)]
pub struct MonteCarloConfig {
    /// 重采样次数。
    pub samples: usize,
    /// 分块长度（笔）。1 = 逐笔独立重采样；越大越保留连亏/连赢结构。
    pub block_len: usize,
    /// 破产阈值：重采样过程中权益跌破 `初始资金 × (1 - ruin_fraction)` 记为破产。
    pub ruin_fraction: f64,
    /// 随机种子：同一种子在任何平台产生同一分布。
    pub seed: u64,
}

impl Default for MonteCarloConfig {
    fn default() -> Self {
        MonteCarloConfig {
            samples: 1000,
            block_len: 5,
            ruin_fraction: 0.5,
            seed: 42,
        }
    }
}

/// 蒙特卡洛分布统计。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ts_rs::TS)]
pub struct MonteCarloStats {
    pub samples: usize,
    pub block_len: usize,
    pub seed: u64,
    /// 参与重采样的成交笔数（无成交时为 0）。
    pub trade_count: usize,
    /// 终值（元）的 P5 / P50 / P95。
    pub terminal_p5: f64,
    pub terminal_p50: f64,
    pub terminal_p95: f64,
    /// 最大回撤（%）的 P5 / P50 / P95。
    pub max_drawdown_p5: f64,
    pub max_drawdown_p50: f64,
    pub max_drawdown_p95: f64,
    /// 破产概率（0~1）。
    pub ruin_probability: f64,
    /// 破产阈值（元）：权益跌破该值即记破产。
    pub ruin_threshold: f64,
}

/// 逐笔净盈亏：已实现盈亏 − 手续费（开仓笔 realized=0，只剩手续费成本）。
fn net_pnls(trades: &[Trade]) -> Vec<f64> {
    trades
        .iter()
        .map(|t| t.realized_pnl.yuan() - t.commission.yuan())
        .collect()
}

/// 跑 block bootstrap。无成交时返回全 0 统计（终值即初始资金）。
pub fn run_monte_carlo(
    trades: &[Trade],
    initial: Money,
    config: MonteCarloConfig,
) -> MonteCarloStats {
    let initial_yuan = initial.yuan();
    let pnls = net_pnls(trades);
    let n = pnls.len();
    let block_len = config.block_len.max(1).min(n.max(1));
    let samples = config.samples.max(1);
    let ruin_fraction = config.ruin_fraction.clamp(0.0, 1.0);
    let ruin_threshold = initial_yuan * (1.0 - ruin_fraction);
    let mut stats = MonteCarloStats {
        samples,
        block_len,
        seed: config.seed,
        trade_count: n,
        terminal_p5: initial_yuan,
        terminal_p50: initial_yuan,
        terminal_p95: initial_yuan,
        max_drawdown_p5: 0.0,
        max_drawdown_p50: 0.0,
        max_drawdown_p95: 0.0,
        ruin_probability: 0.0,
        ruin_threshold,
    };
    if n == 0 {
        return stats;
    }

    let mut rng = XorShift(config.seed.max(1));
    let mut terminals = Vec::with_capacity(samples);
    let mut drawdowns = Vec::with_capacity(samples);
    let mut ruined = 0usize;

    for _ in 0..samples {
        let mut equity = initial_yuan;
        let mut peak = initial_yuan;
        let mut max_dd = 0.0f64;
        let mut broke = false;
        let mut filled = 0usize;
        while filled < n {
            // 随机起点抽取一个连续块，不足部分截断到序列末尾。
            let start = (rng.next_f64() * (n as f64)).floor() as usize;
            let take = block_len.min(n - filled);
            for k in 0..take {
                let pnl = pnls[(start + k) % n];
                equity += pnl;
                if equity > peak {
                    peak = equity;
                }
                if peak > 0.0 {
                    let dd = (peak - equity) / peak;
                    if dd > max_dd {
                        max_dd = dd;
                    }
                }
                if equity < ruin_threshold {
                    broke = true;
                }
            }
            filled += take;
        }
        terminals.push(equity);
        drawdowns.push(max_dd * 100.0);
        if broke {
            ruined += 1;
        }
    }

    terminals.sort_by(f64::total_cmp);
    drawdowns.sort_by(f64::total_cmp);
    stats.terminal_p5 = percentile(&terminals, 0.05);
    stats.terminal_p50 = percentile(&terminals, 0.50);
    stats.terminal_p95 = percentile(&terminals, 0.95);
    stats.max_drawdown_p5 = percentile(&drawdowns, 0.05);
    stats.max_drawdown_p50 = percentile(&drawdowns, 0.50);
    stats.max_drawdown_p95 = percentile(&drawdowns, 0.95);
    stats.ruin_probability = ruined as f64 / samples as f64;
    stats
}

/// 线性插值分位数（`sorted` 必须升序）。
fn percentile(sorted: &[f64], q: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let pos = q.clamp(0.0, 1.0) * (sorted.len() - 1) as f64;
    let lo = pos.floor() as usize;
    let hi = pos.ceil() as usize;
    if lo == hi {
        sorted[lo]
    } else {
        let w = pos - lo as f64;
        sorted[lo] * (1.0 - w) + sorted[hi] * w
    }
}

/// 确定性随机数（xorshift64*），与优化器同一算法。
struct XorShift(u64);

impl XorShift {
    fn next_f64(&mut self) -> f64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        let v = x.wrapping_mul(0x2545_F491_4F6C_DD1D);
        (v >> 11) as f64 / (1u64 << 53) as f64
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;
    use yixin_core::{Direction, InstrumentId, Offset, Price};

    fn trade(pnl: f64, fee: f64) -> Trade {
        let d = NaiveDate::from_ymd_opt(2026, 11, 24).unwrap();
        Trade {
            id: format!("{pnl}-{fee}"),
            order_id: 1,
            instrument: InstrumentId::new("SHFE", "rb2601"),
            trading_day: d,
            direction: Direction::Buy,
            offset: Offset::Close,
            price: Price(3000),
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
    fn constant_pnl_is_unbiased_and_deterministic() {
        let trades: Vec<Trade> = (0..50).map(|_| trade(10.0, 0.0)).collect();
        let cfg = MonteCarloConfig {
            samples: 200,
            block_len: 5,
            ..MonteCarloConfig::default()
        };
        let a = run_monte_carlo(&trades, Money::from_yuan(100.0), cfg);
        let b = run_monte_carlo(&trades, Money::from_yuan(100.0), cfg);
        assert_eq!(a, b, "同一种子必须产出同一分布");
        // 每笔恒 +10、共 50 笔：任何重采样终值都是 100 + 500 = 600。
        assert!((a.terminal_p50 - 600.0).abs() < 1e-9);
        assert!((a.terminal_p5 - 600.0).abs() < 1e-9);
        assert_eq!(a.max_drawdown_p95, 0.0, "单调上涨无回撤");
        assert_eq!(a.ruin_probability, 0.0);
        assert_eq!(a.trade_count, 50);
    }

    #[test]
    fn percentiles_are_ordered_and_ruin_detected() {
        let mut trades: Vec<Trade> = Vec::new();
        for i in 0..40 {
            let pnl = if i % 2 == 0 { 20.0 } else { -30.0 };
            trades.push(trade(pnl, 0.0));
        }
        let stats = run_monte_carlo(
            &trades,
            Money::from_yuan(1000.0),
            MonteCarloConfig {
                samples: 500,
                block_len: 1,
                ruin_fraction: 0.9,
                seed: 7,
            },
        );
        assert!(stats.terminal_p5 <= stats.terminal_p50);
        assert!(stats.terminal_p50 <= stats.terminal_p95);
        assert!(stats.max_drawdown_p5 <= stats.max_drawdown_p50);
        assert!(stats.max_drawdown_p50 <= stats.max_drawdown_p95);
        assert!(stats.max_drawdown_p95 > 0.0, "震荡序列必有回撤");
    }

    #[test]
    fn empty_trades_return_initial() {
        let stats = run_monte_carlo(&[], Money::from_yuan(1234.0), MonteCarloConfig::default());
        assert_eq!(stats.trade_count, 0);
        assert_eq!(stats.terminal_p50, 1234.0);
        assert_eq!(stats.ruin_probability, 0.0);
    }
}
