//! 主力连续拼接。
//!
//! 三个必做处理（缺一个回测就会失真）：
//! 1. **换月规则**：按持仓量最大切换，且需连续 N 日确认，避免临界点来回切；
//! 2. **跳空处理**：直接拼接保留真实跳空，价差调整让指标连续但绝对价格被平移；
//! 3. **换月日成交**：本模块只输出换月事件，持仓「平旧开新」由引擎/策略负责，
//!    不允许假装持仓自动迁移。

use std::collections::{BTreeMap, BTreeSet};

use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use yixin_core::{Bar, InstrumentId, Price};

use crate::error::{DataError, Result};

#[derive(Debug, Clone)]
pub struct ContractSeries {
    pub instrument: InstrumentId,
    pub bars: Vec<Bar>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdjustMode {
    /// 直接拼接：保留真实跳空，指标会失真。
    None,
    /// 价差调整：换月点平移后续合约价格，指标连续。
    Diff,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RollEvent {
    pub trading_day: NaiveDate,
    pub from: String,
    pub to: String,
    /// 换月缺口（tick）：旧合约前收 - 新合约当日开。
    pub gap_ticks: i64,
}

#[derive(Debug, Clone, Default)]
pub struct ContinuousResult {
    pub bars: Vec<Bar>,
    pub rolls: Vec<RollEvent>,
}

/// 把多个合约的分钟线拼成主力连续。
///
/// `confirm_days = 2` 表示挑战者需连续 2 个交易日持仓量超过当前主力才切换。
pub fn stitch_continuous(
    series: &[ContractSeries],
    mode: AdjustMode,
    confirm_days: usize,
) -> Result<ContinuousResult> {
    if series.is_empty() {
        return Err(DataError::Empty("主力连续：没有输入合约".into()));
    }
    let confirm_days = confirm_days.max(1);

    let mut per_contract: Vec<BTreeMap<NaiveDate, Bar>> = Vec::with_capacity(series.len());
    let mut days: BTreeSet<NaiveDate> = BTreeSet::new();
    for s in series {
        let mut m = BTreeMap::new();
        for b in &s.bars {
            days.insert(b.trading_day);
            m.insert(b.trading_day, b.clone());
        }
        if m.is_empty() {
            return Err(DataError::Empty(format!("合约 {} 无数据", s.instrument)));
        }
        per_contract.push(m);
    }

    let mut out: Vec<Bar> = Vec::new();
    let mut rolls: Vec<RollEvent> = Vec::new();
    let mut current: Option<usize> = None;
    let mut challenger: Option<usize> = None;
    let mut streak = 0usize;
    let mut shift: i64 = 0;
    let mut last_close: Option<Price> = None;

    for day in days {
        // 当日各合约持仓量，选最大者（缺数据的合约不参与）。
        let best = (0..series.len())
            .filter_map(|i| per_contract[i].get(&day).map(|b| (i, b.open_interest)))
            .max_by_key(|&(i, oi)| (oi, i == current.unwrap_or(usize::MAX)));

        let Some((mut winner, _)) = best else {
            continue;
        };

        if let Some(cur) = current {
            if winner != cur && per_contract[winner].contains_key(&day) {
                if challenger == Some(winner) {
                    streak += 1;
                } else {
                    challenger = Some(winner);
                    streak = 1;
                }
                if streak < confirm_days {
                    winner = cur;
                }
            } else {
                challenger = None;
                streak = 0;
            }
        }

        if current != Some(winner) {
            if let Some(cur) = current {
                let gap = last_close
                    .zip(per_contract[winner].get(&day))
                    .map(|(lc, nb)| lc.ticks() - nb.open.ticks())
                    .unwrap_or(0);
                rolls.push(RollEvent {
                    trading_day: day,
                    from: series[cur].instrument.to_string(),
                    to: series[winner].instrument.to_string(),
                    gap_ticks: gap,
                });
                if mode == AdjustMode::Diff {
                    shift += gap;
                }
            }
            current = Some(winner);
            challenger = None;
            streak = 0;
        }

        let Some(bar) = per_contract[winner].get(&day).cloned() else {
            continue;
        };
        last_close = Some(bar.close);

        let mut bar = bar;
        if shift != 0 {
            bar.open = Price(bar.open.ticks() - shift);
            bar.high = Price(bar.high.ticks() - shift);
            bar.low = Price(bar.low.ticks() - shift);
            bar.close = Price(bar.close.ticks() - shift);
            bar.limit_up = bar.limit_up.map(|p| Price(p.ticks() - shift));
            bar.limit_down = bar.limit_down.map(|p| Price(p.ticks() - shift));
        }
        out.push(bar);
    }

    if out.is_empty() {
        return Err(DataError::Empty("主力连续：拼接结果为空".into()));
    }
    Ok(ContinuousResult { bars: out, rolls })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 11, d).unwrap()
    }

    fn bars(contract: &str, rows: &[(u32, i64, i64)]) -> ContractSeries {
        let id: InstrumentId = contract.parse().unwrap();
        ContractSeries {
            instrument: id.clone(),
            bars: rows
                .iter()
                .map(|&(d, px, oi)| {
                    Bar::new(
                        id.clone(),
                        day(d),
                        day(d).and_hms_opt(9, 1, 0).unwrap(),
                        Price(px),
                        Price(px + 10),
                        Price(px - 10),
                        Price(px + 5),
                        100,
                        oi,
                    )
                })
                .collect(),
        }
    }

    #[test]
    fn switches_with_confirmation() {
        // 11-10/11：A 主力；11-12 起 B 持仓量连续超越
        let a = bars(
            "SHFE.rb2601",
            &[
                (10, 3000, 5000),
                (11, 3010, 5000),
                (12, 3020, 4000),
                (13, 3030, 4000),
            ],
        );
        let b = bars(
            "SHFE.rb2605",
            &[
                (10, 3100, 4000),
                (11, 3110, 4000),
                (12, 3120, 6000),
                (13, 3130, 6000),
            ],
        );
        let r = stitch_continuous(&[a, b], AdjustMode::None, 2).unwrap();
        // 11-12 是挑战第 1 天，仍用 A；11-13 确认后切 B
        assert_eq!(r.rolls.len(), 1);
        assert_eq!(r.rolls[0].trading_day, day(13));
        assert_eq!(r.rolls[0].from, "SHFE.rb2601");
        assert_eq!(r.rolls[0].to, "SHFE.rb2605");
        assert_eq!(r.bars.last().unwrap().close, Price(3135));
    }

    #[test]
    fn diff_adjustment_makes_close_continuous() {
        let a = bars("SHFE.rb2601", &[(10, 3000, 5000), (11, 3000, 5000)]);
        let b = bars("SHFE.rb2605", &[(12, 3100, 9000), (13, 3110, 9000)]);
        let r = stitch_continuous(&[a, b], AdjustMode::Diff, 1).unwrap();
        // 换月缺口 = 3005 - 3100 = -95，后续价格整体 +95
        assert_eq!(r.rolls[0].gap_ticks, -95);
        assert_eq!(r.bars[2].open, Price(3195));
        assert_eq!(r.bars[3].close, Price(3210));
    }

    #[test]
    fn no_roll_when_single_contract() {
        let a = bars("SHFE.rb2601", &[(10, 3000, 5000), (11, 3010, 5000)]);
        let r = stitch_continuous(&[a], AdjustMode::None, 2).unwrap();
        assert!(r.rolls.is_empty());
        assert_eq!(r.bars.len(), 2);
    }

    #[test]
    fn empty_input_is_error() {
        assert!(stitch_continuous(&[], AdjustMode::None, 2).is_err());
    }
}
