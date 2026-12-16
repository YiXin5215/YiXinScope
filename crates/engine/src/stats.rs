//! 回测置信区间：对日收益率做 block bootstrap，给出 Sharpe 与年化收益的区间估计。
//!
//! 固定种子 + 自实现 PRNG，保证同一数据两次回测结果逐位一致（可复现）。
//! 块长 5 保留短期自相关，重采样 1000 次取 2.5% / 97.5% 分位。

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::config::DailyEquity;

/// 重采样次数与块长（固定值，保证报告口径稳定）。
pub const BOOTSTRAP_SAMPLES: usize = 1_000;
pub const BOOTSTRAP_BLOCK: usize = 5;

/// 回测绩效的 95% 置信区间。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct BootstrapCI {
    /// 置信水平（0.95）。
    pub confidence: f64,
    pub block_len: usize,
    pub samples: usize,
    pub seed: u64,
    pub sharpe_low: f64,
    pub sharpe_high: f64,
    /// 年化收益率区间（百分比）。
    pub annual_return_low: f64,
    pub annual_return_high: f64,
}

/// SplitMix64：小、快、确定性，避免引入 rand 依赖。
struct SplitMix64(u64);

impl SplitMix64 {
    fn new(seed: u64) -> Self {
        SplitMix64(seed)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// `[0, bound)` 的均匀整数；`bound == 0` 时返回 0。
    fn below(&mut self, bound: usize) -> usize {
        if bound == 0 {
            0
        } else {
            (self.next_u64() % bound as u64) as usize
        }
    }
}

fn mean_sd(xs: &[f64]) -> (f64, f64) {
    if xs.is_empty() {
        return (0.0, 0.0);
    }
    let mean = xs.iter().sum::<f64>() / xs.len() as f64;
    if xs.len() < 2 {
        return (mean, 0.0);
    }
    let var = xs.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / (xs.len() - 1) as f64;
    (mean, var.sqrt())
}

fn quantile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((p * (sorted.len() - 1) as f64).round() as usize).min(sorted.len() - 1);
    sorted[idx]
}

/// 由日权益序列计算 95% 置信区间；样本不足或波动为 0 时返回 `None`。
pub fn bootstrap_ci(
    daily: &[DailyEquity],
    seed: u64,
    samples: usize,
    block_len: usize,
) -> Option<BootstrapCI> {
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
    if returns.len() < block_len.max(2) * 2 {
        return None;
    }
    let n = returns.len();
    let block = block_len.clamp(2, n);
    let blocks = n.div_ceil(block);
    let mut rng = SplitMix64::new(seed);
    let mut shard: Vec<f64> = Vec::with_capacity(samples);
    let mut annual: Vec<f64> = Vec::with_capacity(samples);
    for _ in 0..samples {
        let mut resampled = Vec::with_capacity(n);
        for _ in 0..blocks {
            let start = rng.below(n.saturating_sub(block) + 1);
            resampled.extend_from_slice(&returns[start..start + block]);
        }
        resampled.truncate(n);
        let (mean, sd) = mean_sd(&resampled);
        let sharpe = if sd > 0.0 {
            mean / sd * 252f64.sqrt()
        } else {
            0.0
        };
        let growth: f64 = resampled.iter().map(|r| 1.0 + r).product();
        let ann = if growth > 0.0 {
            (growth.powf(252.0 / n as f64) - 1.0) * 100.0
        } else {
            -100.0
        };
        shard.push(sharpe);
        annual.push(ann);
    }
    shard.sort_by(|a, b| a.total_cmp(b));
    annual.sort_by(|a, b| a.total_cmp(b));
    Some(BootstrapCI {
        confidence: 0.95,
        block_len: block,
        samples,
        seed,
        sharpe_low: quantile(&shard, 0.025),
        sharpe_high: quantile(&shard, 0.975),
        annual_return_low: quantile(&annual, 0.025),
        annual_return_high: quantile(&annual, 0.975),
    })
}

/// 便捷入口：默认块长与重采样次数。
pub fn default_bootstrap_ci(daily: &[DailyEquity]) -> Option<BootstrapCI> {
    bootstrap_ci(daily, 42, BOOTSTRAP_SAMPLES, BOOTSTRAP_BLOCK)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    fn daily(equities: &[f64]) -> Vec<DailyEquity> {
        equities
            .iter()
            .enumerate()
            .map(|(i, eq)| DailyEquity {
                trading_day: NaiveDate::from_ymd_opt(2026, 1, 1).unwrap()
                    + chrono::Duration::days(i as i64),
                equity: *eq,
                pnl: 0.0,
                commission: 0.0,
                trade_count: 0,
            })
            .collect()
    }

    #[test]
    fn same_data_is_reproducible() {
        let d = daily(&[
            100.0, 101.0, 99.5, 102.0, 100.5, 103.0, 101.0, 104.0, 102.0, 105.0,
        ]);
        let a = bootstrap_ci(&d, 7, 200, 3).unwrap();
        let b = bootstrap_ci(&d, 7, 200, 3).unwrap();
        assert_eq!(a, b, "同种子结果必须逐位相同");
        assert_eq!(a.seed, 7);
        assert!(a.sharpe_low <= a.sharpe_high);
        assert!(a.annual_return_low <= a.annual_return_high);
    }

    #[test]
    fn too_few_samples_returns_none() {
        assert!(bootstrap_ci(&daily(&[100.0, 101.0]), 42, 100, 5).is_none());
        assert!(bootstrap_ci(&[], 42, 100, 5).is_none());
    }

    #[test]
    fn positive_drift_has_positive_annual_interval() {
        // 每日在 +0.4% / 0.0% 间交替：正漂移且存在波动，区间应显著为正。
        let mut eq = 100.0;
        let mut series = vec![eq];
        for i in 0..60 {
            eq *= if i % 2 == 0 { 1.004 } else { 1.0 };
            series.push(eq);
        }
        let ci = bootstrap_ci(&daily(&series), 42, 300, 5).unwrap();
        assert!(ci.annual_return_low > 0.0, "{}", ci.annual_return_low);
        assert!(ci.sharpe_high > ci.sharpe_low);
    }
}
