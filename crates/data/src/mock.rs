//! 确定性模拟行情数据生成：没有真实数据源时也能生成历史日线，
//! 跑通「数据入库 → 行情页 → 回测」全链路。
//!
//! 用确定性 xorshift 随机游走，同一 seed 每次生成完全相同的序列，
//! 便于回归测试与「同样的图看两次」的演示。

use chrono::{Datelike, Duration, NaiveDate, Weekday};
use crossbeam_channel::Sender;
use yixin_core::{Bar, Event, InstrumentId, Price};

/// 模拟行情配置。
#[derive(Debug, Clone)]
pub struct MockConfig {
    pub instrument: InstrumentId,
    pub start_date: NaiveDate,
    /// 生成多少根日线。
    pub bars: usize,
    pub start_price: f64,
    /// 最小变动价位。
    pub tick_size: f64,
    /// 日波动率（例如 0.015 = 1.5%）。
    pub daily_vol: f64,
    /// 随机种子。
    pub seed: u64,
    /// 每根 bar 的成交量基准。
    pub base_volume: i64,
}

impl Default for MockConfig {
    fn default() -> Self {
        MockConfig {
            instrument: "SHFE.rb".parse().expect("内置合约"),
            start_date: NaiveDate::from_ymd_opt(2024, 1, 2).expect("合法日期"),
            bars: 500,
            start_price: 3500.0,
            tick_size: 1.0,
            daily_vol: 0.015,
            seed: 20260101,
            base_volume: 100_000,
        }
    }
}

/// 确定性模拟行情源。
pub struct MockMd {
    cfg: MockConfig,
    state: u64,
    price: f64,
    date: NaiveDate,
    emitted: usize,
}

impl MockMd {
    pub fn new(cfg: MockConfig) -> Self {
        let seed = cfg.seed.max(1);
        MockMd {
            state: seed,
            price: cfg.start_price,
            date: cfg.start_date,
            emitted: 0,
            cfg,
        }
    }

    pub fn config(&self) -> &MockConfig {
        &self.cfg
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.state = x;
        x
    }

    /// 标准正态近似（12 个均匀分布求和，够用且稳定）。
    fn next_normal(&mut self) -> f64 {
        let mut sum = 0.0;
        for _ in 0..12 {
            let u = (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64;
            sum += u;
        }
        sum - 6.0
    }

    fn snap(&self, x: f64) -> i64 {
        (x / self.cfg.tick_size).round() as i64
    }

    /// 生成下一根日线；跳过周末。
    pub fn next_bar(&mut self) -> Option<Bar> {
        if self.emitted >= self.cfg.bars {
            return None;
        }
        self.date += Duration::days(1);
        while matches!(self.date.weekday(), Weekday::Sat | Weekday::Sun) {
            self.date += Duration::days(1);
        }
        self.emitted += 1;

        let open = self.price;
        let ret = self.next_normal() * self.cfg.daily_vol;
        let close = (open * (1.0 + ret)).max(self.cfg.tick_size);
        let high = open.max(close) * (1.0 + self.next_normal().abs() * self.cfg.daily_vol * 0.5);
        let low = (open.min(close) * (1.0 - self.next_normal().abs() * self.cfg.daily_vol * 0.5))
            .max(self.cfg.tick_size);
        self.price = close;

        let volume = (self.cfg.base_volume as f64
            * (0.5 + (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64))
            .round() as i64;
        let dt = self.date.and_hms_opt(15, 0, 0).expect("15:00 恒定合法");

        Some(Bar::new(
            self.cfg.instrument.clone(),
            self.date,
            dt,
            Price(self.snap(open)),
            Price(self.snap(high)),
            Price(self.snap(low)),
            Price(self.snap(close)),
            volume,
            (volume / 10).max(1),
        ))
    }

    pub fn bars(&mut self) -> Vec<Bar> {
        let mut out = Vec::with_capacity(self.cfg.bars);
        while let Some(bar) = self.next_bar() {
            out.push(bar);
        }
        out
    }

    /// 把生成的 bar 逐根推入事件通道（`tx.send` 失败即停止）。
    pub fn pump(&mut self, tx: &Sender<Event>) {
        while let Some(bar) = self.next_bar() {
            if tx.send(Event::Bar(bar)).is_err() {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(seed: u64) -> MockConfig {
        MockConfig {
            bars: 30,
            seed,
            ..MockConfig::default()
        }
    }

    #[test]
    fn deterministic_for_same_seed() {
        let a = MockMd::new(cfg(7)).bars();
        let b = MockMd::new(cfg(7)).bars();
        assert_eq!(a, b);
    }

    #[test]
    fn different_seed_differs() {
        let a = MockMd::new(cfg(7)).bars();
        let b = MockMd::new(cfg(8)).bars();
        assert_ne!(a, b);
    }

    #[test]
    fn bars_are_ordered_and_weekday_only() {
        let bars = MockMd::new(cfg(1)).bars();
        assert_eq!(bars.len(), 30);
        for w in bars.windows(2) {
            assert!(w[1].dt > w[0].dt);
        }
        assert!(
            bars.iter()
                .all(|b| !matches!(b.dt.date().weekday(), Weekday::Sat | Weekday::Sun))
        );
        assert!(
            bars.iter()
                .all(|b| b.high >= b.low && b.high >= b.open && b.low <= b.close)
        );
    }

    #[test]
    fn pump_sends_all_bars() {
        let (tx, rx) = crossbeam_channel::unbounded();
        MockMd::new(cfg(3)).pump(&tx);
        drop(tx);
        let count = rx.into_iter().count();
        assert_eq!(count, 30);
    }
}
