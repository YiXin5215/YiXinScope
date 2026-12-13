//! 数据质量检查：在回测/研究前发现脏数据，避免结论被异常值污染。
//!
//! 检查项分为「错误」（阻断回测）与「警告」（可继续，但需知情）：
//! - 时间戳重复 / 乱序
//! - 价格非正、OHLC 关系非法
//! - 成交量/持仓量为负、零成交量
//! - 超出涨跌停价
//! - 单日 bar 数明显偏少（相对中位数）
//! - 区间内缺失工作日

use std::collections::{BTreeMap, BTreeSet};

use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use ts_rs::TS;
use yixin_core::Bar;

use crate::store::Coverage;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Error,
    Warning,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct QualityIssue {
    /// 机器可读的错误码，便于前端着色/过滤。
    pub code: String,
    pub severity: Severity,
    /// 命中条数。
    pub count: usize,
    /// 人类可读说明（含样例）。
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct QualityReport {
    pub dataset: String,
    pub rows: usize,
    pub trading_days: usize,
    /// 没有 Error 级问题时为 true。
    pub ok: bool,
    pub issues: Vec<QualityIssue>,
}

impl QualityReport {
    pub fn error_count(&self) -> usize {
        self.issues
            .iter()
            .filter(|i| i.severity == Severity::Error)
            .map(|i| i.count)
            .sum()
    }

    pub fn warning_count(&self) -> usize {
        self.issues
            .iter()
            .filter(|i| i.severity == Severity::Warning)
            .map(|i| i.count)
            .sum()
    }
}

/// 校验内存中的 bar 序列。
pub fn validate_bars(dataset: impl Into<String>, bars: &[Bar]) -> QualityReport {
    let mut issues = Vec::new();
    let days: BTreeSet<NaiveDate> = bars.iter().map(|b| b.trading_day).collect();
    let mut report = QualityReport {
        dataset: dataset.into(),
        rows: bars.len(),
        trading_days: days.len(),
        ok: true,
        issues: Vec::new(),
    };
    if bars.is_empty() {
        issues.push(QualityIssue {
            code: "empty".into(),
            severity: Severity::Error,
            count: 1,
            detail: "数据为空".into(),
        });
        report.issues = issues;
        report.ok = false;
        return report;
    }

    // 重复 / 乱序时间戳
    let mut seen = BTreeSet::new();
    let mut duplicates = Vec::new();
    for b in bars {
        if !seen.insert(b.dt) {
            duplicates.push(b.dt);
        }
    }
    if !duplicates.is_empty() {
        issues.push(QualityIssue {
            code: "duplicate_timestamp".into(),
            severity: Severity::Error,
            count: duplicates.len(),
            detail: format!(
                "{} 个重复时间戳，例如 {}",
                duplicates.len(),
                sample_times(&duplicates)
            ),
        });
    }
    let mut unsorted = 0usize;
    for w in bars.windows(2) {
        if w[1].dt < w[0].dt {
            unsorted += 1;
        }
    }
    if unsorted > 0 {
        issues.push(QualityIssue {
            code: "unsorted_timestamp".into(),
            severity: Severity::Warning,
            count: unsorted,
            detail: format!("{unsorted} 处时间倒退，建议按 dt 排序后再入库"),
        });
    }

    // 价格合法性
    let mut bad_price = Vec::new();
    let mut bad_ohlc = Vec::new();
    let mut limit_breach = Vec::new();
    for b in bars {
        if b.open.ticks() <= 0 || b.high.ticks() <= 0 || b.low.ticks() <= 0 || b.close.ticks() <= 0
        {
            bad_price.push(b.dt);
        }
        if b.high < b.low || b.high < b.open.max(b.close) || b.low > b.open.min(b.close) {
            bad_ohlc.push(b.dt);
        }
        if let Some(up) = b.limit_up {
            if b.high > up {
                limit_breach.push((b.dt, "高于涨停"));
            }
        }
        if let Some(dn) = b.limit_down {
            if b.low < dn {
                limit_breach.push((b.dt, "低于跌停"));
            }
        }
    }
    if !bad_price.is_empty() {
        issues.push(QualityIssue {
            code: "non_positive_price".into(),
            severity: Severity::Error,
            count: bad_price.len(),
            detail: format!(
                "{} 根 bar 存在非正价格，例如 {}",
                bad_price.len(),
                sample_times(&bad_price)
            ),
        });
    }
    if !bad_ohlc.is_empty() {
        issues.push(QualityIssue {
            code: "invalid_ohlc".into(),
            severity: Severity::Error,
            count: bad_ohlc.len(),
            detail: format!(
                "{} 根 bar 的 OHLC 关系非法（high/low 未包住 open/close），例如 {}",
                bad_ohlc.len(),
                sample_times(&bad_ohlc)
            ),
        });
    }
    if !limit_breach.is_empty() {
        issues.push(QualityIssue {
            code: "limit_breach".into(),
            severity: Severity::Error,
            count: limit_breach.len(),
            detail: format!(
                "{} 根 bar 价格越过涨跌停，例如 {} {}",
                limit_breach.len(),
                limit_breach[0].0,
                limit_breach[0].1
            ),
        });
    }

    // 成交量 / 持仓量
    let negative_volume = bars
        .iter()
        .filter(|b| b.volume < 0 || b.open_interest < 0)
        .count();
    if negative_volume > 0 {
        issues.push(QualityIssue {
            code: "negative_volume".into(),
            severity: Severity::Error,
            count: negative_volume,
            detail: format!("{negative_volume} 根 bar 的成交量或持仓量为负"),
        });
    }
    let zero_volume = bars.iter().filter(|b| b.volume == 0).count();
    if zero_volume > 0 {
        let pct = zero_volume as f64 / bars.len() as f64 * 100.0;
        issues.push(QualityIssue {
            code: "zero_volume".into(),
            severity: Severity::Warning,
            count: zero_volume,
            detail: format!("{zero_volume} 根 bar 成交量为 0（{pct:.1}%），可能是停牌或采集缺口"),
        });
    }

    // 单日 bar 数偏少（低于中位数 80%）
    let mut per_day: BTreeMap<NaiveDate, usize> = BTreeMap::new();
    for b in bars {
        *per_day.entry(b.trading_day).or_default() += 1;
    }
    let mut counts: Vec<usize> = per_day.values().copied().collect();
    counts.sort_unstable();
    let median = counts[counts.len() / 2];
    if median > 0 {
        let threshold = (median as f64 * 0.8).floor() as usize;
        let thin: Vec<NaiveDate> = per_day
            .iter()
            .filter(|(_, n)| **n < threshold)
            .map(|(d, _)| *d)
            .collect();
        if !thin.is_empty() {
            issues.push(QualityIssue {
                code: "thin_day".into(),
                severity: Severity::Warning,
                count: thin.len(),
                detail: format!(
                    "{} 个交易日 bar 数低于中位数 {} 的 80%，例如 {}",
                    thin.len(),
                    median,
                    thin.iter()
                        .take(5)
                        .map(|d| d.to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            });
        }
    }

    // 缺失工作日
    let cov = Coverage::from_bars(bars);
    if cov.missing_weekdays > 0 {
        issues.push(QualityIssue {
            code: "missing_weekday".into(),
            severity: Severity::Warning,
            count: cov.missing_weekdays,
            detail: format!(
                "区间内缺失 {} 个工作日（未扣节假日，需人工确认）",
                cov.missing_weekdays
            ),
        });
    }

    report.ok = !issues.iter().any(|i| i.severity == Severity::Error);
    report.issues = issues;
    report
}

fn sample_times(times: &[chrono::NaiveDateTime]) -> String {
    times
        .iter()
        .take(3)
        .map(|t| t.to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use yixin_core::{InstrumentId, Price};

    fn bar(day: u32, hour: u32, px: i64) -> Bar {
        let d = NaiveDate::from_ymd_opt(2026, 11, day).unwrap();
        Bar::new(
            InstrumentId::new("SHFE", "rb2601"),
            d,
            d.and_hms_opt(hour, 0, 0).unwrap(),
            Price(px),
            Price(px + 5),
            Price(px - 5),
            Price(px + 2),
            1000,
            50_000,
        )
    }

    #[test]
    fn clean_data_passes() {
        let bars = vec![bar(12, 9, 3000), bar(12, 10, 3010), bar(13, 9, 3020)];
        let r = validate_bars("test", &bars);
        assert!(r.ok);
        assert_eq!(r.rows, 3);
        assert_eq!(r.trading_days, 2);
        assert!(r.issues.is_empty());
    }

    #[test]
    fn duplicate_and_bad_ohlc_are_errors() {
        let mut bad = bar(12, 9, 3000);
        bad.high = Price(2990); // high < low
        let bars = vec![bar(12, 9, 3000), bar(12, 9, 3000), bad];
        let r = validate_bars("test", &bars);
        assert!(!r.ok);
        let codes: Vec<&str> = r.issues.iter().map(|i| i.code.as_str()).collect();
        assert!(codes.contains(&"duplicate_timestamp"));
        assert!(codes.contains(&"invalid_ohlc"));
        assert!(r.error_count() >= 2);
    }

    #[test]
    fn negative_and_zero_volume() {
        let mut b = bar(12, 9, 3000);
        b.volume = -1;
        let mut z = bar(12, 10, 3010);
        z.volume = 0;
        let r = validate_bars("test", &[b, z]);
        assert!(!r.ok);
        assert!(r.issues.iter().any(|i| i.code == "negative_volume"));
        assert!(r.issues.iter().any(|i| i.code == "zero_volume"));
    }

    #[test]
    fn thin_day_is_warning() {
        let mut bars = Vec::new();
        for hour in 9..18 {
            bars.push(bar(12, hour, 3000));
        }
        bars.push(bar(13, 9, 3000));
        let r = validate_bars("test", &bars);
        assert!(r.ok);
        assert!(r.issues.iter().any(|i| i.code == "thin_day"));
    }
}
