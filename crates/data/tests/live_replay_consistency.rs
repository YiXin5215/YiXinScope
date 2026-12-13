//! 实盘合成（`BarSet`）与回放聚合（`aggregate_bars`）的一致性。
//!
//! 这是「回测赚钱、实盘亏钱」的唯一可执行防线：同一批 tick 分别走
//! 「实时合成」与「先落 1m、再离线聚合」两条路径，逐根对比 OHLCV 与时间戳。
//! 任何改动 bar 合成或重采样的提交都必须通过这里。

use chrono::{Duration, NaiveDate, NaiveDateTime};
use yixin_core::{Bar, InstrumentId, Price, Tick, Timeframe};
use yixin_data::{BarSet, aggregate_bars};

fn instrument() -> InstrumentId {
    InstrumentId::new("SHFE", "rb2601")
}

/// 夜盘 21:00 起、按 10 秒一笔、持续约 5.5 小时：必然跨越零点与多个周期边界。
///
/// 交易日固定为次一日，与 CTP 夜盘归属一致；成交量按笔递增，并在中段插入
/// 一笔大成交量，用于验证差分与累加在跨周期时都不丢量。
fn ticks() -> Vec<Tick> {
    let trade_day = NaiveDate::from_ymd_opt(2026, 11, 20).unwrap();
    let start = NaiveDate::from_ymd_opt(2026, 11, 19)
        .unwrap()
        .and_hms_opt(21, 0, 0)
        .unwrap();
    let mut out = Vec::with_capacity(2000);
    let mut cum = 0_i64;
    for i in 0..2000_i64 {
        let dt: NaiveDateTime = start + Duration::seconds(i * 10);
        let px = Price(3000 + (i % 37) - 18);
        let step = if i == 500 { 1000 } else { i % 5 + 1 };
        cum += step;
        out.push(Tick {
            instrument: instrument(),
            trading_day: trade_day,
            dt,
            last: px,
            open: Price(3000),
            high: px,
            low: px,
            pre_close: Price(2990),
            volume: cum,
            open_interest: 1000 + i,
            bid1: None,
            ask1: None,
            limit_up: None,
            limit_down: None,
            bids: Vec::new(),
            asks: Vec::new(),
        });
    }
    // 收尾：按分钟推进 62 笔零成交 tick，把 1h 以内的未完成 bar 全部顶到闭合。
    // 这段没有成交量，两条路径都会得到同样的空 bar，比较才有意义。
    let last = out.last().unwrap().clone();
    for k in 1..=62_i64 {
        out.push(Tick {
            dt: last.dt + Duration::minutes(k),
            volume: last.volume,
            ..last.clone()
        });
    }
    out
}

/// 对比用的紧凑视图：不一致时能直接看出是哪根 bar 的哪个字段。
fn fingerprint(bar: &Bar) -> (NaiveDateTime, i64, i64, i64, i64, i64, String, NaiveDate) {
    (
        bar.dt,
        bar.open.0,
        bar.high.0,
        bar.low.0,
        bar.close.0,
        bar.volume,
        bar.instrument.to_string(),
        bar.trading_day,
    )
}

#[test]
fn live_synthesis_matches_replay_aggregation() {
    for period in ["5m", "15m", "1h"] {
        let tf: Timeframe = period.parse().unwrap();
        let mut set = BarSet::new([Timeframe::M1, tf]);
        let mut live_m1: Vec<Bar> = Vec::new();
        let mut live_big: Vec<Bar> = Vec::new();
        for tick in ticks() {
            for (p, bar) in set.on_tick(&tick) {
                if p == Timeframe::M1 {
                    live_m1.push(bar);
                } else {
                    live_big.push(bar);
                }
            }
        }

        let replay_big = aggregate_bars(&live_m1, period).expect("聚合应成功");
        // 最后一根大周期 K 线在实时侧尚未闭合（等下一个桶的 tick），回放侧却能看到
        // 它，属于正常差异；只比较实时侧已闭合的区间。
        let last_closed = live_big.last().map(|b| b.dt);
        let replay_big: Vec<Bar> = replay_big
            .into_iter()
            .filter(|b| Some(b.dt) <= last_closed)
            .collect();
        assert!(
            !live_big.is_empty(),
            "{period}: 实时侧没有产出任何 K 线，测试数据不足"
        );
        assert_eq!(
            live_big.len(),
            replay_big.len(),
            "{period}: K 线根数不一致（实时 {} / 回放 {}）",
            live_big.len(),
            replay_big.len()
        );
        for (live, replay) in live_big.iter().zip(replay_big.iter()) {
            assert_eq!(
                fingerprint(live),
                fingerprint(replay),
                "{period}: 第 {} 根不一致",
                replay.dt
            );
        }

        // 1m 自身也必须能被聚合还原，防止分桶口径被改坏。
        let replay_m1 = aggregate_bars(&live_m1, "1m").expect("1m 聚合应成功");
        let live_m1_fp: Vec<_> = live_m1.iter().map(fingerprint).collect();
        let replay_m1_fp: Vec<_> = replay_m1.iter().map(fingerprint).collect();
        assert_eq!(live_m1_fp, replay_m1_fp, "1m 回放与实时不一致");
    }
}

#[test]
fn aggregation_preserves_total_volume_across_periods() {
    let mut set = BarSet::new([Timeframe::M1, Timeframe::M5]);
    let mut m1_volume = 0;
    let mut m5_volume = 0;
    for tick in ticks() {
        for (p, bar) in set.on_tick(&tick) {
            match p {
                Timeframe::M1 => m1_volume += bar.volume,
                Timeframe::M5 => m5_volume += bar.volume,
                _ => {}
            }
        }
    }
    // 收尾 tick 之后两套周期的闭合根数不同，但总成交量必须处处守恒。
    assert_eq!(m1_volume, m5_volume, "1m 与 5m 的成交量合计应相等");
}
