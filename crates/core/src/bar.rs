//! 分钟线 Bar。

use chrono::{NaiveDate, NaiveDateTime};
use serde::{Deserialize, Serialize};

use crate::instrument::InstrumentId;
use crate::price::Price;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bar {
    pub instrument: InstrumentId,
    /// 归属交易日（夜盘已修正），按日统计只用它。
    pub trading_day: NaiveDate,
    /// 真实自然时间，图表 x 轴用它。
    pub dt: NaiveDateTime,
    pub open: Price,
    pub high: Price,
    pub low: Price,
    pub close: Price,
    pub volume: i64,
    pub open_interest: i64,
    /// 涨停价（可选，用于撮合时判断封板）。
    #[serde(default)]
    pub limit_up: Option<Price>,
    /// 跌停价。
    #[serde(default)]
    pub limit_down: Option<Price>,
}

impl Bar {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        instrument: InstrumentId,
        trading_day: NaiveDate,
        dt: NaiveDateTime,
        open: Price,
        high: Price,
        low: Price,
        close: Price,
        volume: i64,
        open_interest: i64,
    ) -> Self {
        Bar {
            instrument,
            trading_day,
            dt,
            open,
            high,
            low,
            close,
            volume,
            open_interest,
            limit_up: None,
            limit_down: None,
        }
    }

    /// 开盘即涨停（封单时买单不成交）。
    pub fn opens_limit_up(&self) -> bool {
        self.limit_up.is_some_and(|up| self.open >= up)
    }

    /// 开盘即跌停。
    pub fn opens_limit_down(&self) -> bool {
        self.limit_down.is_some_and(|dn| self.open <= dn)
    }

    /// 区间是否穿越某价格（含端点）。
    pub fn crosses(&self, price: Price) -> bool {
        price >= self.low && price <= self.high
    }

    pub fn is_bullish(&self) -> bool {
        self.close >= self.open
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bar(o: i64, h: i64, l: i64, c: i64) -> Bar {
        let d = NaiveDate::from_ymd_opt(2026, 11, 13).unwrap();
        Bar::new(
            InstrumentId::new("SHFE", "rb2601"),
            d,
            d.and_hms_opt(9, 1, 0).unwrap(),
            Price(o),
            Price(h),
            Price(l),
            Price(c),
            100,
            1000,
        )
    }

    #[test]
    fn crossing_is_inclusive() {
        let b = bar(100, 110, 90, 105);
        assert!(b.crosses(Price(90)));
        assert!(b.crosses(Price(110)));
        assert!(!b.crosses(Price(89)));
        assert!(!b.crosses(Price(111)));
    }

    #[test]
    fn limit_flags() {
        let mut b = bar(110, 110, 100, 110);
        b.limit_up = Some(Price(110));
        assert!(b.opens_limit_up());
        b.limit_down = Some(Price(100));
        assert!(!b.opens_limit_down());
    }
}
