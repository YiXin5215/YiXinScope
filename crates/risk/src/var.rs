//! 历史模拟 VaR / CVaR：给定各腿头寸价值与日收益率序列，计算组合分位数损失。
//!
//! 纯计算、无 IO：取数由应用层完成（逐合约日线），这里只负责对齐日期与分位数。
//! 缺日线数据的腿由调用方跳过并计数，结果通过 `coverage` 标注覆盖率。

use std::collections::BTreeMap;

use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// 一条腿的历史收益样本。
#[derive(Debug, Clone)]
pub struct VarLeg {
    /// 该腿的绝对市值（|手数| × 最新价 × 乘数），只用于加权，不带方向。
    pub value: f64,
    /// 日收益率序列 `(交易日, 收益率)`，正负号即多空方向。
    pub returns: Vec<(NaiveDate, f64)>,
}

/// 组合 VaR 结果（金额口径，正数表示潜在亏损）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, TS)]
pub struct PortfolioVar {
    /// 参与计算的组合市值（各腿绝对值之和）。
    pub value: f64,
    /// 95% 置信度历史模拟 VaR（金额）。
    pub var_95: f64,
    /// 99% 置信度历史模拟 VaR（金额）。
    pub var_99: f64,
    /// 95% 条件 VaR（超过 VaR 的尾部平均损失）。
    pub cvar_95: f64,
    /// 99% 条件 VaR。
    pub cvar_99: f64,
    /// 参与计算的腿数。
    pub included: usize,
    /// 因缺数据被跳过的腿数。
    pub skipped: usize,
    /// 覆盖率 = included / (included + skipped)。
    pub coverage: f64,
    /// 共同样本的交易日数。
    pub days: usize,
}

/// 取分位数对应下标（升序序列，`p` 为累计概率如 0.05）。
fn quantile_index(n: usize, p: f64) -> usize {
    if n == 0 {
        return 0;
    }
    let idx = (p * n as f64).floor() as usize;
    idx.min(n - 1)
}

/// 历史模拟 VaR / CVaR。
///
/// 只使用所有腿都存在的交易日（交集），保证组合收益不是用 0 填充出来的；
/// 交集不足 2 天或没有有效腿时返回 `None`。
pub fn portfolio_var(legs: &[VarLeg]) -> Option<PortfolioVar> {
    if legs.is_empty() {
        return None;
    }
    let mut common: Option<BTreeMap<NaiveDate, ()>> = None;
    for leg in legs {
        let dates: BTreeMap<NaiveDate, ()> = leg.returns.iter().map(|(d, _)| (*d, ())).collect();
        common = Some(match common {
            None => dates,
            Some(prev) => prev
                .into_keys()
                .filter(|d| dates.contains_key(d))
                .map(|d| (d, ()))
                .collect(),
        });
    }
    let dates: Vec<NaiveDate> = common?.into_keys().collect();
    if dates.len() < 2 {
        return None;
    }
    // 各腿按日期索引收益率，逐日加权求和得到组合日盈亏（金额）。
    let indexed: Vec<(f64, BTreeMap<NaiveDate, f64>)> = legs
        .iter()
        .map(|leg| {
            (
                leg.value,
                leg.returns.iter().copied().collect::<BTreeMap<_, _>>(),
            )
        })
        .collect();
    let mut pnl: Vec<f64> = dates
        .iter()
        .map(|d| {
            indexed
                .iter()
                .map(|(value, returns)| value * returns.get(d).copied().unwrap_or(0.0))
                .sum()
        })
        .collect();
    pnl.sort_by(|a, b| a.total_cmp(b));

    let n = pnl.len();
    let var_95 = -pnl[quantile_index(n, 0.05)];
    let var_99 = -pnl[quantile_index(n, 0.01)];
    let tail_95 = &pnl[..=quantile_index(n, 0.05)];
    let tail_99 = &pnl[..=quantile_index(n, 0.01)];
    let mean = |xs: &[f64]| xs.iter().sum::<f64>() / xs.len().max(1) as f64;

    let value: f64 = legs.iter().map(|l| l.value).sum();
    Some(PortfolioVar {
        value,
        var_95: var_95.max(0.0),
        var_99: var_99.max(0.0),
        cvar_95: (-mean(tail_95)).max(0.0),
        cvar_99: (-mean(tail_99)).max(0.0),
        included: legs.len(),
        skipped: 0,
        coverage: 1.0,
        days: n,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 11, day).unwrap()
    }

    #[test]
    fn empty_legs_have_no_var() {
        assert!(portfolio_var(&[]).is_none());
    }

    #[test]
    fn var_matches_quantile() {
        // 单腿 100 元，收益 -5% / -2% / 0% / +1% / +3%。
        let leg = VarLeg {
            value: 100.0,
            returns: vec![
                (d(10), -0.05),
                (d(11), -0.02),
                (d(12), 0.0),
                (d(13), 0.01),
                (d(14), 0.03),
            ],
        };
        let v = portfolio_var(&[leg]).unwrap();
        assert_eq!(v.days, 5);
        assert!((v.value - 100.0).abs() < 1e-9);
        // 5% 分位下标 0：-5 元 → VaR 5 元。
        assert!((v.var_95 - 5.0).abs() < 1e-9);
        assert!((v.var_99 - 5.0).abs() < 1e-9);
        assert!((v.cvar_95 - 5.0).abs() < 1e-9);
    }

    #[test]
    fn legs_are_value_weighted_and_signed() {
        // A 腿 100 元做多，B 腿 100 元做空（收益取反），组合抵消为 0。
        let a = VarLeg {
            value: 100.0,
            returns: vec![(d(10), 0.05), (d(11), -0.05), (d(12), 0.01), (d(13), -0.01)],
        };
        let b = VarLeg {
            value: 100.0,
            returns: vec![(d(10), -0.05), (d(11), 0.05), (d(12), -0.01), (d(13), 0.01)],
        };
        let v = portfolio_var(&[a, b]).unwrap();
        assert_eq!(v.included, 2);
        assert!(v.var_95.abs() < 1e-9, "对冲后无风险：{}", v.var_95);
    }

    #[test]
    fn missing_dates_are_intersected() {
        let a = VarLeg {
            value: 100.0,
            returns: vec![(d(10), -0.1), (d(11), 0.02), (d(12), 0.01)],
        };
        let b = VarLeg {
            value: 100.0,
            returns: vec![(d(11), -0.03), (d(12), 0.02), (d(13), 0.04)],
        };
        let v = portfolio_var(&[a, b]).unwrap();
        assert_eq!(v.days, 2, "只用两腿共同的交易日");
    }
}
