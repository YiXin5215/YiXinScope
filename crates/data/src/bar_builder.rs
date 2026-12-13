//! 由实时 [`Tick`] 合成 K 线。
//!
//! CTP 的 `volume` 是当日累计成交量，这里按相邻 tick 的累计量差分得到单根
//! K 线的成交量。只有时间跨过周期边界时才吐出一根已完成的 K 线，当前未完成
//! 的一根由 [`BarBuilder::current`] 暴露给调用方（前端展示、落盘兜底）。
//!
//! 两个维度都要隔离：
//! - 合约：一个会话里多标的 tick 交错到达，共用实例会把 A 的成交价写进 B 的 K 线；
//! - 周期：同一合约同时产出 1m 与 5m 时也必须各建一个，见 [`BarSet`]。
//!
//! 分桶口径与离线聚合（[`crate::aggregate_bars`]）共用
//! [`yixin_core::timeframe::floor_to_minutes`]，保证实盘与回放逐根一致。

use std::collections::HashMap;

use chrono::{NaiveDateTime, Timelike};
use yixin_core::{Bar, InstrumentId, Tick, Timeframe};

/// 单合约单周期的 K 线合成器。
#[derive(Debug)]
pub struct BarBuilder {
    period: Timeframe,
    current: Option<Bar>,
    /// 上一条 tick 的当日累计成交量。
    last_cum_volume: Option<i64>,
    /// 上一条被接受的 tick 时间，用于过滤乱序重推。
    last_dt: Option<NaiveDateTime>,
}

impl Default for BarBuilder {
    fn default() -> Self {
        BarBuilder::new()
    }
}

impl BarBuilder {
    /// 1 分钟合成器（落盘与回放的基准周期）。
    pub fn new() -> Self {
        BarBuilder::with_period(Timeframe::M1)
    }

    /// 按指定周期合成。
    ///
    /// 只支持日内分钟周期；`tick` / `1d` 不是分钟桶，传入时按 `1m` 处理，
    /// 让调用方拿到的对齐方式始终确定，而不是得到一批错位的 K 线。
    pub fn with_period(period: Timeframe) -> Self {
        BarBuilder {
            period: if period.is_intraday() {
                period
            } else {
                Timeframe::M1
            },
            current: None,
            last_cum_volume: None,
            last_dt: None,
        }
    }

    /// 本实例的合成周期。
    pub fn period(&self) -> Timeframe {
        self.period
    }

    /// 当前未完成的 K 线。
    pub fn current(&self) -> Option<&Bar> {
        self.current.as_ref()
    }

    /// 取走未完成的 K 线（会话停止时补齐落盘）。
    pub fn take_current(&mut self) -> Option<Bar> {
        self.current.take()
    }

    /// 送入一条 tick：跨周期边界时返回上一根已完成的 K 线。
    ///
    /// - 价格无效（≤0）的 tick 直接忽略；
    /// - 时间早于上一条已接受 tick 的乱序重推直接忽略；
    /// - 成交量按累计量差分，跨交易日/重启导致累计量回退时按 0 处理。
    pub fn on_tick(&mut self, tick: &Tick) -> Option<Bar> {
        if self.last_dt.is_some_and(|prev| tick.dt < prev) {
            return None;
        }
        if tick.last.ticks() <= 0 {
            return None;
        }
        self.last_dt = Some(tick.dt);
        let bucket = self
            .period
            .bucket_start(tick.dt)
            .unwrap_or_else(|| truncate_minute(tick.dt));
        let delta = self
            .last_cum_volume
            .map_or(0, |prev| (tick.volume - prev).max(0));
        self.last_cum_volume = Some(tick.volume);

        let rolled = self.current.as_ref().is_some_and(|b| b.dt != bucket);
        let finished = if rolled { self.current.take() } else { None };

        match self.current.as_mut() {
            Some(bar) => {
                bar.high = bar.high.max(tick.last);
                bar.low = bar.low.min(tick.last);
                bar.close = tick.last;
                bar.volume += delta;
                bar.open_interest = tick.open_interest;
                bar.limit_up = tick.limit_up;
                bar.limit_down = tick.limit_down;
            }
            None => {
                let mut bar = Bar::new(
                    tick.instrument.clone(),
                    tick.trading_day,
                    bucket,
                    tick.last,
                    tick.last,
                    tick.last,
                    tick.last,
                    delta,
                    tick.open_interest,
                );
                bar.limit_up = tick.limit_up;
                bar.limit_down = tick.limit_down;
                self.current = Some(bar);
            }
        }
        finished
    }
}

/// 多合约多周期实时合成：按 `(合约, 周期)` 各建一个 [`BarBuilder`]。
///
/// 会话里 tick 按合约交错到达，同一个 builder 会让不同合约的成交写进同一根
/// K 线；同一合约需要 1m 落盘 + 5m 驱动时也需要两个实例，否则两边互相截断。
#[derive(Debug, Default)]
pub struct BarSet {
    /// 需要合成的周期（由细到粗，仅日内周期）。
    periods: Vec<Timeframe>,
    builders: HashMap<(InstrumentId, Timeframe), BarBuilder>,
}

impl BarSet {
    /// 由周期集合构造；非日内周期（`tick`/`1d`）被过滤，不参与分钟合成。
    pub fn new(periods: impl IntoIterator<Item = Timeframe>) -> Self {
        let mut periods: Vec<Timeframe> = periods.into_iter().filter(|p| p.is_intraday()).collect();
        periods.sort();
        periods.dedup();
        BarSet {
            periods,
            builders: HashMap::new(),
        }
    }

    /// 当前参与合成的周期，由细到粗。
    pub fn periods(&self) -> &[Timeframe] {
        &self.periods
    }

    /// 送入一条 tick，返回本次闭合的全部 K 线（按周期由细到粗）。
    pub fn on_tick(&mut self, tick: &Tick) -> Vec<(Timeframe, Bar)> {
        let periods = self.periods.clone();
        let mut out = Vec::new();
        for period in periods {
            let builder = self
                .builders
                .entry((tick.instrument.clone(), period))
                .or_insert_with(|| BarBuilder::with_period(period));
            if let Some(bar) = builder.on_tick(tick) {
                out.push((period, bar));
            }
        }
        out
    }

    /// 指定合约与周期的未完成 K 线。
    pub fn current(&self, instrument: &InstrumentId, period: Timeframe) -> Option<&Bar> {
        self.builders
            .get(&(instrument.clone(), period))
            .and_then(|b| b.current())
    }

    /// 全部未完成 K 线，按 `(合约, 周期)` 顺序；供前端展示与停止时补齐。
    pub fn currents(&self) -> Vec<(Timeframe, &Bar)> {
        let mut rows: Vec<(Timeframe, &Bar)> = self
            .builders
            .values()
            .filter_map(|b| b.current().map(|bar| (b.period(), bar)))
            .collect();
        rows.sort_by(|a, b| a.1.instrument.cmp(&b.1.instrument).then(a.0.cmp(&b.0)));
        rows
    }

    /// 取走全部未完成 K 线（会话停止时落盘）。
    pub fn drain_current(&mut self) -> Vec<(Timeframe, Bar)> {
        let mut out: Vec<(Timeframe, Bar)> = self
            .builders
            .values_mut()
            .filter_map(|b| {
                let period = b.period();
                b.take_current().map(|bar| (period, bar))
            })
            .collect();
        out.sort_by(|a, b| a.1.instrument.cmp(&b.1.instrument).then(a.0.cmp(&b.0)));
        out
    }
}

fn truncate_minute(dt: NaiveDateTime) -> NaiveDateTime {
    dt.with_second(0)
        .and_then(|d| d.with_nanosecond(0))
        .unwrap_or(dt)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;
    use yixin_core::{InstrumentId, Price};

    fn tick_of(inst: &str, min: u32, sec: u32, px: i64, cum_volume: i64) -> Tick {
        let d = NaiveDate::from_ymd_opt(2026, 11, 19).unwrap();
        Tick {
            instrument: InstrumentId::new("SHFE", inst),
            trading_day: d,
            dt: d.and_hms_opt(9, min, sec).unwrap(),
            last: Price(px),
            open: Price(3000),
            high: Price(px),
            low: Price(px),
            pre_close: Price(2990),
            volume: cum_volume,
            open_interest: 1000,
            bid1: None,
            ask1: None,
            limit_up: None,
            limit_down: None,
            bids: Vec::new(),
            asks: Vec::new(),
        }
    }

    fn tick(min: u32, sec: u32, px: i64, cum_volume: i64) -> Tick {
        tick_of("rb2601", min, sec, px, cum_volume)
    }

    #[test]
    fn aggregates_ticks_until_minute_rolls_over() {
        let mut b = BarBuilder::new();
        assert!(b.on_tick(&tick(0, 0, 3010, 100)).is_none());
        assert!(b.on_tick(&tick(0, 20, 3015, 130)).is_none());
        assert!(b.on_tick(&tick(0, 40, 3005, 160)).is_none());

        let cur = b.current().expect("已有未完成 K 线");
        assert_eq!(
            cur.dt,
            NaiveDate::from_ymd_opt(2026, 11, 19)
                .unwrap()
                .and_hms_opt(9, 0, 0)
                .unwrap()
        );
        assert_eq!(cur.open, Price(3010));
        assert_eq!(cur.high, Price(3015));
        assert_eq!(cur.low, Price(3005));
        assert_eq!(cur.close, Price(3005));
        // 首条 tick 无差分基准，第二、三条各贡献 30 手。
        assert_eq!(cur.volume, 60);

        let next = tick(1, 1, 3020, 200);
        let done = b.on_tick(&next).expect("跨分钟应吐出上一根");
        assert_eq!(done.dt.hour(), 9);
        assert_eq!(done.dt.minute(), 0);
        assert_eq!(done.close, Price(3005));
        assert_eq!(done.volume, 60);

        let cur = b.current().expect("新分钟 K 线");
        assert_eq!(cur.dt.minute(), 1);
        assert_eq!(cur.open, Price(3020));
        // 跨分钟那一笔的增量记入新 K 线。
        assert_eq!(cur.volume, 40);
    }

    #[test]
    fn ignores_zero_price_and_out_of_order_ticks() {
        let mut b = BarBuilder::new();
        assert!(b.on_tick(&tick(0, 30, 0, 10)).is_none());
        assert!(b.current().is_none());

        assert!(b.on_tick(&tick(0, 40, 3000, 100)).is_none());
        // 早于上一条 tick 的乱序重推不改变已合成内容。
        assert!(b.on_tick(&tick(0, 10, 3900, 120)).is_none());
        assert_eq!(b.current().unwrap().high, Price(3000));
        assert_eq!(b.current().unwrap().volume, 0);
    }

    #[test]
    fn cumulative_volume_reset_counts_as_zero() {
        let mut b = BarBuilder::new();
        b.on_tick(&tick(0, 5, 3000, 500));
        // 新交易日累计量回退。
        b.on_tick(&tick(0, 20, 3001, 5));
        assert_eq!(b.current().unwrap().volume, 0);
    }

    #[test]
    fn five_minute_builder_aligns_on_natural_boundaries() {
        let mut b = BarBuilder::with_period(Timeframe::M5);
        assert_eq!(b.period(), Timeframe::M5);
        b.on_tick(&tick(0, 0, 3000, 100));
        b.on_tick(&tick(4, 59, 3010, 140));
        let done = b.on_tick(&tick(5, 0, 3020, 180)).expect("跨 5 分钟边界");
        assert_eq!(done.dt.minute(), 0);
        assert_eq!(done.open, Price(3000));
        assert_eq!(done.high, Price(3010));
        assert_eq!(done.close, Price(3010));
        // 首笔无差分基准；4:59 与 5:00 各 40 手，后者归入新桶。
        assert_eq!(done.volume, 40);
        let cur = b.current().unwrap();
        assert_eq!(cur.dt.minute(), 5);
        assert_eq!(cur.volume, 40);
    }

    #[test]
    fn non_intraday_period_falls_back_to_one_minute() {
        assert_eq!(
            BarBuilder::with_period(Timeframe::Tick).period(),
            Timeframe::M1
        );
        assert_eq!(
            BarBuilder::with_period(Timeframe::D1).period(),
            Timeframe::M1
        );
    }

    #[test]
    fn bars_do_not_leak_between_instruments() {
        let mut set = BarSet::new([Timeframe::M1]);
        // 两条合约的 tick 交错到达，各自成 bar。
        set.on_tick(&tick_of("rb2601", 0, 10, 3000, 100));
        set.on_tick(&tick_of("hc2601", 0, 20, 4000, 50));
        set.on_tick(&tick_of("rb2601", 0, 30, 3050, 130));
        set.on_tick(&tick_of("hc2601", 0, 40, 4010, 70));
        let done = set.on_tick(&tick_of("hc2601", 1, 0, 4020, 90));
        assert_eq!(done.len(), 1);
        let (period, hc) = &done[0];
        assert_eq!(*period, Timeframe::M1);
        assert_eq!(hc.instrument.to_string(), "SHFE.hc2601");
        assert_eq!(hc.open, Price(4000));
        assert_eq!(hc.close, Price(4010));
        // 首笔无差分基准，第二笔 20 手；跨分钟那一笔（20 手）归入新 K 线。
        assert_eq!(hc.volume, 20);

        // rb 的未完成 K 线只含 rb 的成交，未被 hc 污染。
        let rb = set
            .current(&InstrumentId::new("SHFE", "rb2601"), Timeframe::M1)
            .expect("rb 当前 bar");
        assert_eq!(rb.high, Price(3050));
        assert_eq!(rb.open, Price(3000));
        assert_eq!(rb.volume, 30);
    }

    #[test]
    fn same_instrument_feeds_multiple_periods_independently() {
        let mut set = BarSet::new([Timeframe::M1, Timeframe::M5]);
        assert_eq!(set.periods().len(), 2);

        let mut closed: Vec<(Timeframe, Bar)> = Vec::new();
        // 5 分钟内每分钟一笔，累计量递增 10；第 6 分钟触发两条路径的边界。
        for (i, min) in [0u32, 1, 2, 3, 4, 5].into_iter().enumerate() {
            let cum = 100 + (i as i64 + 1) * 10;
            closed.extend(set.on_tick(&tick(min, 0, 3000 + i as i64, cum)));
        }
        // 1m：第 1..5 分钟各闭合一根；5m：第 5 分钟闭合一根。
        let m1: Vec<&Bar> = closed
            .iter()
            .filter(|(p, _)| *p == Timeframe::M1)
            .map(|(_, b)| b)
            .collect();
        let m5: Vec<&Bar> = closed
            .iter()
            .filter(|(p, _)| *p == Timeframe::M5)
            .map(|(_, b)| b)
            .collect();
        assert_eq!(m1.len(), 5);
        assert_eq!(m5.len(), 1);
        assert_eq!(m5[0].dt.minute(), 0);
        // 跨周期边界的成交量守恒：5m 一根 = 其覆盖的 5 根 1m 之和。
        let covered: i64 = m1.iter().map(|b| b.volume).sum();
        assert_eq!(m5[0].volume, covered);
        assert_eq!(m5[0].close, m1[4].close);
    }

    #[test]
    fn drain_current_flushes_every_pair() {
        let mut set = BarSet::new([Timeframe::M1, Timeframe::M15]);
        set.on_tick(&tick_of("rb2601", 0, 5, 3000, 10));
        set.on_tick(&tick_of("hc2601", 0, 6, 4000, 20));
        let drained = set.drain_current();
        assert_eq!(drained.len(), 4);
        assert!(set.currents().is_empty());
    }
}
