//! 合约规格：回测精度的地基。
//!
//! - `tick_size` / `multiplier` 决定价格换算与名义价值；
//! - `margin_rate` 用期货公司实际加收后的费率；
//! - 平今手续费必须单独配置，否则日内策略成本被严重低估。

use std::fmt;
use std::str::FromStr;

use chrono::{NaiveTime, Timelike};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::error::{CoreError, Result};
use crate::instrument::InstrumentId;
use crate::money::Money;
use crate::option::OptionSpec;
use crate::order::{Direction, Offset};
use crate::position::Side;
use crate::price::Price;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, ts_rs::TS)]
#[serde(untagged)]
pub enum CommissionRate {
    /// 按名义价值比例，如 0.0001。
    Ratio(f64),
    /// 按手固定收费，如 `{ per_lot = 3.0 }`。
    PerLot { per_lot: f64 },
}

impl CommissionRate {
    pub fn money(&self, notional: Money, qty: i64) -> Money {
        match self {
            CommissionRate::Ratio(r) => Money::from_yuan(notional.yuan() * r),
            CommissionRate::PerLot { per_lot } => Money::from_yuan(per_lot * qty as f64),
        }
    }
}

/// 一个交易小节，如 `21:00-23:00`；跨零点时 `ends_next_day = true`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Session {
    pub start: NaiveTime,
    pub end: NaiveTime,
    pub ends_next_day: bool,
}

impl Session {
    pub fn parse(s: &str) -> Result<Self> {
        let (a, b) = s
            .split_once('-')
            .ok_or_else(|| CoreError::InvalidSession(s.to_string()))?;
        let start = parse_time(a)?;
        let end = parse_time(b)?;
        Ok(Session {
            start,
            end,
            ends_next_day: end <= start,
        })
    }

    pub fn contains(&self, t: NaiveTime) -> bool {
        if self.ends_next_day {
            t >= self.start || t <= self.end
        } else {
            t >= self.start && t <= self.end
        }
    }
}

fn parse_time(s: &str) -> Result<NaiveTime> {
    let mut it = s.trim().split(':');
    let h: u32 = it
        .next()
        .and_then(|x| x.parse().ok())
        .ok_or_else(|| CoreError::InvalidSession(s.to_string()))?;
    let m: u32 = it
        .next()
        .and_then(|x| x.parse().ok())
        .ok_or_else(|| CoreError::InvalidSession(s.to_string()))?;
    NaiveTime::from_hms_opt(h, m, 0).ok_or_else(|| CoreError::InvalidSession(s.to_string()))
}

impl fmt::Display for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:02}:{:02}-{:02}:{:02}",
            self.start.hour(),
            self.start.minute(),
            self.end.hour(),
            self.end.minute()
        )
    }
}

impl FromStr for Session {
    type Err = CoreError;
    fn from_str(s: &str) -> Result<Self> {
        Session::parse(s)
    }
}

impl Serialize for Session {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for Session {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ts_rs::TS)]
pub struct InstrumentSpec {
    #[ts(type = "string")]
    pub id: InstrumentId,
    #[serde(default)]
    pub name: String,
    /// 最小变动价位（元）。
    pub tick_size: f64,
    /// 合约乘数（吨/手、克/手…）。
    pub multiplier: i64,
    /// 保证金率（期货公司实收）。
    pub margin_rate: f64,
    pub commission_open: CommissionRate,
    pub commission_close: CommissionRate,
    #[serde(default)]
    pub commission_close_today: Option<CommissionRate>,
    #[serde(default)]
    #[ts(type = "string[]")]
    pub session: Vec<Session>,
    /// 涨跌停板比例，用于合成数据的涨跌停标记（0 表示不设）。
    #[serde(default)]
    pub price_limit_pct: f64,
    /// 期权静态属性；期货为 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub option: Option<OptionSpec>,
}

/// 合约规格查询接口：引擎与策略上下文只依赖它，不依赖具体数据实现。
pub trait SpecSource: Send + Sync {
    fn spec(&self, id: &InstrumentId) -> Option<InstrumentSpec>;

    fn tick_size(&self, id: &InstrumentId) -> f64 {
        self.spec(id).map(|s| s.tick_size).unwrap_or(1.0)
    }
}

impl InstrumentSpec {
    /// 每手每 tick 的金额（分），用于整数化盈亏计算。
    pub fn cents_per_tick_per_lot(&self) -> i64 {
        (self.tick_size * self.multiplier as f64 * 100.0).round() as i64
    }

    /// 名义价值 = 价格 × 乘数 × 手数。
    pub fn notional(&self, price: Price, qty: i64) -> Money {
        Money::from_yuan(price.to_f64(self.tick_size) * self.multiplier as f64 * qty as f64)
    }

    /// 保证金占用。
    pub fn margin(&self, price: Price, qty: i64) -> Money {
        Money::from_yuan(self.notional(price, qty).yuan() * self.margin_rate)
    }

    pub fn is_option(&self) -> bool {
        self.option.is_some()
    }

    /// 期权卖方保证金：以标的期货名义价值 × 保证金率估算。
    ///
    /// 标的价未知时退回行权价，保证不会低估到 0。
    fn option_sell_margin(&self, underlying_price: Option<f64>, qty: i64) -> Money {
        let rate = self
            .option
            .as_ref()
            .and_then(|o| o.sell_margin_rate)
            .unwrap_or(self.margin_rate);
        let price = underlying_price
            .or_else(|| self.option.as_ref().map(|o| o.strike_price))
            .unwrap_or(0.0);
        Money::from_yuan(price * self.multiplier as f64 * qty as f64 * rate)
    }

    /// 持仓保证金（区分期权买方/卖方）。
    ///
    /// - 期货：与 [`Self::margin`] 相同；
    /// - 期权买方：权利金已在成交时全额付清（实盘已从权益扣除，模拟盘已从
    ///   余额扣除），持仓期间不再占用保证金，与柜台 `UseMargin = 0` 一致；
    /// - 期权卖方：按标的期货名义价值 × 保证金率。
    ///
    /// 买方若按权利金计占用，会与「权益里已含该权利金」重复计算：占用率被
    /// 撑到接近 100%，触发保证金熔断并错误冻结可用资金。
    pub fn position_margin(
        &self,
        mark_price: Price,
        _cost_price: Price,
        qty: i64,
        side: Side,
        underlying_price: Option<f64>,
    ) -> Money {
        if self.option.is_none() {
            return self.margin(mark_price, qty);
        }
        match side {
            Side::Long => Money::ZERO,
            Side::Short => self.option_sell_margin(underlying_price, qty),
        }
    }

    /// 开仓所需的资金占用：期货保证金，期权买方权利金，期权卖方保证金。
    ///
    /// 手续费由调用方另行叠加。
    pub fn open_cost(
        &self,
        price: Price,
        qty: i64,
        direction: Direction,
        underlying_price: Option<f64>,
    ) -> Money {
        if self.option.is_none() {
            return self.margin(price, qty);
        }
        match direction {
            Direction::Buy => self.notional(price, qty),
            Direction::Sell => self.option_sell_margin(underlying_price, qty),
        }
    }

    /// 手续费；`closing_today` 仅在平仓时生效。
    pub fn commission(&self, price: Price, qty: i64, offset: Offset, closing_today: bool) -> Money {
        let rate = match offset {
            Offset::Open => &self.commission_open,
            _ => {
                if closing_today {
                    self.commission_close_today
                        .as_ref()
                        .unwrap_or(&self.commission_close)
                } else {
                    &self.commission_close
                }
            }
        };
        rate.money(self.notional(price, qty), qty)
    }

    /// 时间是否落在任一小节内。
    pub fn is_in_session(&self, t: NaiveTime) -> bool {
        self.session.is_empty() || self.session.iter().any(|s| s.contains(t))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rb() -> InstrumentSpec {
        InstrumentSpec {
            id: "rb".parse().unwrap(),
            name: "螺纹钢".into(),
            tick_size: 1.0,
            multiplier: 10,
            margin_rate: 0.10,
            commission_open: CommissionRate::Ratio(0.0001),
            commission_close: CommissionRate::Ratio(0.0001),
            commission_close_today: Some(CommissionRate::Ratio(0.0003)),
            session: vec![
                "21:00-23:00".parse().unwrap(),
                "09:00-10:15".parse().unwrap(),
            ],
            price_limit_pct: 0.07,
            option: None,
        }
    }

    #[test]
    fn option_buyer_holds_no_margin() {
        let mut s = rb();
        s.id = "TA701P5500".parse().unwrap();
        s.tick_size = 0.5;
        s.multiplier = 5;
        s.option = Some(OptionSpec {
            option_type: crate::option::OptionType::Put,
            strike_price: 5500.0,
            underlying: "TA701".parse().unwrap(),
            expiry_date: None,
            sell_margin_rate: None,
        });
        let mark = Price::from_f64(54.0, 0.5);
        let cost = Price::from_f64(52.0, 0.5);
        // 买方不再按权利金（52 × 5 × 10 = 2600 元）冻结，否则与权益回补重复计算。
        assert_eq!(
            s.position_margin(mark, cost, 10, Side::Long, Some(2907.0)),
            Money::ZERO
        );
        // 卖方仍按标的 × 乘数 × 保证金率：2907 × 5 × 10 × 10% = 14535 元。
        assert_eq!(
            s.position_margin(mark, cost, 10, Side::Short, Some(2907.0)),
            Money::from_yuan(14_535.0)
        );
        // 开仓仍需权利金：这笔钱在成交时支付，与持仓保证金是两回事。
        assert_eq!(
            s.open_cost(cost, 10, Direction::Buy, Some(2907.0)),
            Money::from_yuan(2_600.0)
        );
    }

    #[test]
    fn session_crosses_midnight() {
        let s: Session = "21:00-02:30".parse().unwrap();
        assert!(s.ends_next_day);
        assert!(s.contains(NaiveTime::from_hms_opt(23, 0, 0).unwrap()));
        assert!(s.contains(NaiveTime::from_hms_opt(1, 0, 0).unwrap()));
        assert!(!s.contains(NaiveTime::from_hms_opt(3, 0, 0).unwrap()));
    }

    #[test]
    fn notional_and_margin() {
        let spec = rb();
        let p = Price(3000);
        assert_eq!(spec.notional(p, 2), Money::from_yuan(60_000.0));
        assert_eq!(spec.margin(p, 2), Money::from_yuan(6_000.0));
        assert_eq!(spec.cents_per_tick_per_lot(), 1000);
    }

    #[test]
    fn option_open_cost_splits_premium_and_margin() {
        let mut s = rb();
        s.id = "rb2612C2750".parse().unwrap();
        s.tick_size = 0.2;
        s.option = Some(OptionSpec {
            option_type: crate::option::OptionType::Call,
            strike_price: 2750.0,
            underlying: "rb2612".parse().unwrap(),
            expiry_date: None,
            sell_margin_rate: None,
        });
        // 买方：权利金 20 元 × 10 乘数 × 2 手 = 400 元。
        assert_eq!(
            s.open_cost(Price(100), 2, Direction::Buy, None),
            Money::from_yuan(400.0)
        );
        // 卖方：标的 3000 × 10 × 2 × 10% = 6000 元。
        assert_eq!(
            s.open_cost(Price(100), 2, Direction::Sell, Some(3000.0)),
            Money::from_yuan(6_000.0)
        );
    }

    #[test]
    fn close_today_uses_separate_rate() {
        let spec = rb();
        let p = Price(3000);
        assert_eq!(
            spec.commission(p, 1, Offset::Open, false),
            Money::from_yuan(3.0)
        );
        assert_eq!(
            spec.commission(p, 1, Offset::Close, false),
            Money::from_yuan(3.0)
        );
        assert_eq!(
            spec.commission(p, 1, Offset::CloseToday, true),
            Money::from_yuan(9.0)
        );
    }

    #[test]
    fn session_filter() {
        let spec = rb();
        assert!(spec.is_in_session(NaiveTime::from_hms_opt(9, 30, 0).unwrap()));
        assert!(!spec.is_in_session(NaiveTime::from_hms_opt(12, 0, 0).unwrap()));
    }

    #[test]
    fn toml_layout_matches_doc() {
        let src = r#"
[[instrument]]
id = "rb"
name = "螺纹钢"
tick_size = 1.0
multiplier = 10
margin_rate = 0.10
commission_open = 0.0001
commission_close = 0.0001
commission_close_today = 0.0003
session = ["21:00-23:00", "09:00-10:15", "10:30-11:30", "13:30-15:00"]
price_limit_pct = 0.07
"#;
        #[derive(Deserialize)]
        struct Wrapper {
            instrument: Vec<InstrumentSpec>,
        }
        let w: Wrapper = toml::from_str(src).unwrap();
        assert_eq!(w.instrument.len(), 1);
        assert_eq!(w.instrument[0].session.len(), 4);
        assert_eq!(w.instrument[0].id.to_string(), "SHFE.rb");
    }
}
