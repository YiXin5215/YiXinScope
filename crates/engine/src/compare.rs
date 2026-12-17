//! 脚本与原生策略的成交级等价性对比（M4-1）。
//!
//! 只对齐「成交」，不比较订单：同一订单被拆成多笔成交属于允许差异，
//! 因此先把同一 bar 内 `(合约, 方向, 开平)` 相同的成交折算成一笔。
//! 对齐时时间窗允许 ±1 根 bar，数量必须精确相等，价格按 tick 计数允许小容差。
//!
//! 不允许的差异（方向、开平、数量、时间偏移超限）必须报出来；宁可误报
//! 也不能漏报——漏报会让错误的原生实现通过等价性检验进入实盘。

use std::collections::HashMap;

use chrono::NaiveDateTime;
use serde::Serialize;
use yixin_core::{Direction, InstrumentId, Offset, Trade};

/// 对比口径。
#[derive(Debug, Clone, Copy)]
pub struct CompareOptions {
    /// 一根 bar 的秒数：时间窗按它取整，允许 ±1 根。
    pub bar_seconds: i64,
    /// 成交价容差（tick 数），默认 1 tick。
    pub price_ticks: f64,
}

impl Default for CompareOptions {
    fn default() -> Self {
        CompareOptions {
            bar_seconds: 60,
            price_ticks: 1.0,
        }
    }
}

/// 折算后的一笔「成交」：同 bar 同键的多笔成交合并，价格为成交均价。
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct TradeLeg {
    /// 桶内第一笔成交时间。
    pub ts: NaiveDateTime,
    /// bar 桶起点（用于时间窗对齐）。
    pub bar: NaiveDateTime,
    pub instrument: String,
    pub direction: String,
    pub offset: String,
    pub qty: i64,
    /// 成交均价（tick 计数，可能是小数）。
    pub price_ticks: f64,
}

/// 一处不一致。
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Mismatch {
    /// 不一致原因（缺成交 / 多成交 / 方向 / 开平 / 数量 / 价格 / 时间）。
    pub reason: String,
    /// 脚本侧成交（缺成交时为空）。
    pub script: Option<TradeLeg>,
    /// 原生侧成交（缺成交时为空）。
    pub native: Option<TradeLeg>,
}

/// 对比结果。
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct CompareReport {
    pub bar_seconds: i64,
    pub price_ticks: f64,
    /// 脚本原始成交笔数。
    pub script_fills: usize,
    /// 原生原始成交笔数。
    pub native_fills: usize,
    /// 折算后的笔数。
    pub script_legs: usize,
    pub native_legs: usize,
    /// 成功对齐的笔数。
    pub matched: usize,
    pub mismatches: Vec<Mismatch>,
}

impl CompareReport {
    /// 是否等价：没有任何不一致。
    pub fn equivalent(&self) -> bool {
        self.mismatches.is_empty()
    }

    /// 第一处不一致（报告用）。
    pub fn first(&self) -> Option<&Mismatch> {
        self.mismatches.first()
    }
}

/// 对比两份成交序列。
pub fn compare_trades(script: &[Trade], native: &[Trade], opts: CompareOptions) -> CompareReport {
    let script_legs = legs(script, opts.bar_seconds);
    let native_legs = legs(native, opts.bar_seconds);
    let mut used = vec![false; native_legs.len()];
    let mut mismatches = Vec::new();
    let mut matched = 0;

    for a in &script_legs {
        let Some((idx, b)) = best_match(a, &native_legs, &used, opts.bar_seconds) else {
            mismatches.push(Mismatch {
                reason: "脚本有成交、原生没有".to_string(),
                script: Some(a.clone()),
                native: None,
            });
            continue;
        };
        used[idx] = true;
        matched += 1;
        if a.direction != b.direction {
            mismatches.push(mismatch("方向不一致", a, b));
        } else if a.offset != b.offset {
            mismatches.push(mismatch("开平不一致", a, b));
        } else if a.qty != b.qty {
            mismatches.push(mismatch("数量不一致", a, b));
        } else if (a.price_ticks - b.price_ticks).abs() > opts.price_ticks + 1e-9 {
            mismatches.push(mismatch("价格超出容差", a, b));
        }
    }

    for (idx, b) in native_legs.iter().enumerate() {
        if !used[idx] {
            mismatches.push(Mismatch {
                reason: "原生有成交、脚本没有".to_string(),
                script: None,
                native: Some(b.clone()),
            });
        }
    }

    CompareReport {
        bar_seconds: opts.bar_seconds,
        price_ticks: opts.price_ticks,
        script_fills: script.len(),
        native_fills: native.len(),
        script_legs: script_legs.len(),
        native_legs: native_legs.len(),
        matched,
        mismatches,
    }
}

fn mismatch(reason: &str, a: &TradeLeg, b: &TradeLeg) -> Mismatch {
    Mismatch {
        reason: reason.to_string(),
        script: Some(a.clone()),
        native: Some(b.clone()),
    }
}

/// 在原生成交里找时间最近、且未被占用的同一 `(合约, 方向, 开平)` 成交。
///
/// 方向与开平参与匹配，因此「同 bar 反手」不会互相抵消；找不到同键候选时
/// 报缺成交，而不是配对到错误方向上。
fn best_match<'a>(
    a: &TradeLeg,
    candidates: &'a [TradeLeg],
    used: &[bool],
    bar_seconds: i64,
) -> Option<(usize, &'a TradeLeg)> {
    let mut best: Option<(usize, &TradeLeg, i64)> = None;
    for (idx, b) in candidates.iter().enumerate() {
        if used[idx] || a.instrument != b.instrument {
            continue;
        }
        if a.direction != b.direction || a.offset != b.offset {
            continue;
        }
        let diff = (a.bar.and_utc().timestamp() - b.bar.and_utc().timestamp()).abs();
        if diff > bar_seconds {
            continue;
        }
        if best.is_none_or(|(_, _, d)| diff < d) {
            best = Some((idx, b, diff));
        }
    }
    best.map(|(idx, b, _)| (idx, b))
}

/// 把成交折算成「同 bar 同键合并」的笔：合并成交量、按量加权求均价。
fn legs(trades: &[Trade], bar_seconds: i64) -> Vec<TradeLeg> {
    let mut agg: HashMap<(InstrumentId, Direction, Offset, i64), TradeLeg> = HashMap::new();
    for t in trades {
        let bar = floor_to_seconds(t.ts, bar_seconds);
        let key = (
            t.instrument.clone(),
            t.direction,
            t.offset,
            bar.and_utc().timestamp(),
        );
        let qty = t.qty.max(0);
        let tick = t.price.ticks() as f64;
        match agg.get_mut(&key) {
            Some(leg) => {
                leg.qty += qty;
                leg.price_ticks = (leg.price_ticks * (leg.qty - qty) as f64 + tick * qty as f64)
                    / leg.qty.max(1) as f64;
                leg.ts = leg.ts.min(t.ts);
            }
            None => {
                agg.insert(
                    key,
                    TradeLeg {
                        ts: t.ts,
                        bar,
                        instrument: t.instrument.to_string(),
                        direction: t.direction.as_str().to_string(),
                        offset: t.offset.as_str().to_string(),
                        qty,
                        price_ticks: tick,
                    },
                );
            }
        }
    }
    let mut out: Vec<TradeLeg> = agg.into_values().collect();
    out.sort_by(|a, b| {
        a.bar
            .and_utc()
            .timestamp()
            .cmp(&b.bar.and_utc().timestamp())
            .then_with(|| a.instrument.cmp(&b.instrument))
            .then_with(|| a.direction.cmp(&b.direction))
            .then_with(|| a.offset.cmp(&b.offset))
    });
    out
}

/// 按 `seconds` 秒的整数倍截断时间戳（用于把成交归到同一根 bar）。
fn floor_to_seconds(ts: NaiveDateTime, seconds: i64) -> NaiveDateTime {
    let step = seconds.max(1);
    let epoch = ts.and_utc().timestamp();
    chrono::DateTime::from_timestamp(epoch.div_euclid(step) * step, 0)
        .map(|d| d.naive_utc())
        .unwrap_or(ts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use yixin_core::{Money, Price};

    fn trade(ts: &str, direction: Direction, offset: Offset, qty: i64, tick: i64) -> Trade {
        Trade {
            id: ts.to_string(),
            order_id: 1,
            instrument: "SHFE.rb2601".parse().unwrap(),
            trading_day: NaiveDateTime::parse_from_str(ts, "%Y-%m-%d %H:%M:%S")
                .unwrap()
                .date(),
            direction,
            offset,
            price: Price::from_ticks(tick),
            qty,
            ts: NaiveDateTime::parse_from_str(ts, "%Y-%m-%d %H:%M:%S").unwrap(),
            commission: Money::ZERO,
            realized_pnl: Money::ZERO,
            combo: None,
            account: String::new(),
            order_ref: String::new(),
        }
    }

    fn base() -> Vec<Trade> {
        vec![
            trade(
                "2026-11-13 09:00:00",
                Direction::Buy,
                Offset::Open,
                1,
                30000,
            ),
            trade(
                "2026-11-13 09:03:00",
                Direction::Sell,
                Offset::Close,
                1,
                30050,
            ),
        ]
    }

    fn opts() -> CompareOptions {
        CompareOptions::default()
    }

    #[test]
    fn identical_trades_are_equivalent() {
        let report = compare_trades(&base(), &base(), opts());
        assert!(report.equivalent(), "{:?}", report.mismatches);
        assert_eq!(report.matched, 2);
        assert_eq!(report.script_legs, 2);
    }

    #[test]
    fn split_fills_are_allowed() {
        // 原生把一笔 5 手拆成 2 + 3 两笔成交，脚本一笔 5 手。
        let script = vec![trade(
            "2026-11-13 09:00:00",
            Direction::Buy,
            Offset::Open,
            5,
            30000,
        )];
        let native = vec![
            trade(
                "2026-11-13 09:00:00",
                Direction::Buy,
                Offset::Open,
                2,
                30000,
            ),
            trade(
                "2026-11-13 09:00:30",
                Direction::Buy,
                Offset::Open,
                3,
                30000,
            ),
        ];
        let report = compare_trades(&script, &native, opts());
        assert!(report.equivalent(), "{:?}", report.mismatches);
        assert_eq!((report.script_legs, report.native_legs), (1, 1));

        // 反过来（脚本拆单）同样允许。
        let report = compare_trades(&native, &script, opts());
        assert!(report.equivalent(), "{:?}", report.mismatches);
    }

    #[test]
    fn one_bar_time_shift_is_allowed() {
        let mut shifted = base();
        shifted[0].ts += chrono::Duration::seconds(50);
        let report = compare_trades(&base(), &shifted, opts());
        assert!(report.equivalent(), "{:?}", report.mismatches);
    }

    #[test]
    fn two_bar_time_shift_is_rejected() {
        let mut shifted = base();
        shifted[0].ts += chrono::Duration::seconds(120);
        let report = compare_trades(&base(), &shifted, opts());
        assert!(!report.equivalent());
        assert_eq!(report.first().unwrap().reason, "脚本有成交、原生没有");
    }

    #[test]
    fn direction_mismatch_is_reported() {
        let mut wrong = base();
        wrong[0].direction = Direction::Sell;
        let report = compare_trades(&base(), &wrong, opts());
        assert!(!report.equivalent());
        let reasons: Vec<_> = report
            .mismatches
            .iter()
            .map(|m| m.reason.as_str())
            .collect();
        assert!(reasons.contains(&"脚本有成交、原生没有"), "{reasons:?}");
        assert!(reasons.contains(&"原生有成交、脚本没有"), "{reasons:?}");
    }

    #[test]
    fn qty_and_price_mismatch_are_reported() {
        let mut wrong_qty = base();
        wrong_qty[0].qty = 2;
        let report = compare_trades(&base(), &wrong_qty, opts());
        assert_eq!(report.first().unwrap().reason, "数量不一致");

        let mut wrong_price = base();
        wrong_price[0].price = Price::from_ticks(30002);
        let report = compare_trades(&base(), &wrong_price, opts());
        assert_eq!(report.first().unwrap().reason, "价格超出容差");

        // 恰好 1 tick 的差异在容差内。
        let mut one_tick = base();
        one_tick[0].price = Price::from_ticks(30001);
        assert!(compare_trades(&base(), &one_tick, opts()).equivalent());
    }

    #[test]
    fn different_instrument_is_not_matched() {
        let mut other = base();
        other[0].instrument = "DCE.i2601".parse().unwrap();
        let report = compare_trades(&base(), &other, opts());
        assert!(!report.equivalent(), "不同合约不能互相抵消");
    }

    #[test]
    fn empty_trades_are_equivalent() {
        assert!(compare_trades(&[], &[], opts()).equivalent());
    }
}
