//! 价格：以「最小变动价位（tick）」为单位的整数。
//!
//! 例如螺纹钢 tick_size = 1.0 元/吨，价格 3568 元 → `Price(3568)`；
//! 若 tick_size = 0.5，价格 3568.5 → `Price(7137)`。
//! 所有比较、加减都在整数域完成，只在 UI / 计算名义价值时用 [`Price::to_f64`] 换回小数。

use serde::{Deserialize, Serialize};

#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Default,
    Serialize,
    Deserialize,
    ts_rs::TS,
)]
#[serde(transparent)]
pub struct Price(pub i64);

impl Price {
    pub const ZERO: Price = Price(0);

    #[inline]
    pub const fn ticks(self) -> i64 {
        self.0
    }

    #[inline]
    pub const fn from_ticks(ticks: i64) -> Self {
        Price(ticks)
    }

    /// 由实际价格换算成 tick 整数（四舍五入，避免 0.1 误差导致少一档）。
    #[inline]
    pub fn from_f64(price: f64, tick_size: f64) -> Self {
        debug_assert!(tick_size > 0.0, "tick_size 必须大于 0");
        if tick_size <= 0.0 || !price.is_finite() {
            return Price(0);
        }
        Price((price / tick_size).round() as i64)
    }

    /// 换回实际价格，仅用于展示与金额计算。
    #[inline]
    pub fn to_f64(self, tick_size: f64) -> f64 {
        self.0 as f64 * tick_size
    }

    #[inline]
    pub fn checked_add(self, other: Price) -> Option<Price> {
        self.0.checked_add(other.0).map(Price)
    }
}

impl std::fmt::Display for Price {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::ops::Add for Price {
    type Output = Price;
    fn add(self, rhs: Price) -> Price {
        Price(self.0 + rhs.0)
    }
}

impl std::ops::Sub for Price {
    type Output = Price;
    fn sub(self, rhs: Price) -> Price {
        Price(self.0 - rhs.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn float_to_tick_is_exact_for_common_tick_sizes() {
        assert_eq!(Price::from_f64(3568.0, 1.0), Price(3568));
        assert_eq!(Price::from_f64(3568.5, 0.5), Price(7137));
        assert_eq!(Price::from_f64(0.1 + 0.2, 0.1), Price(3));
        assert_eq!(Price::from_f64(4832.6, 0.2), Price(24163));
    }

    #[test]
    fn round_trip_display() {
        let p = Price::from_f64(5123.5, 0.5);
        assert_eq!(p.to_f64(0.5), 5123.5);
    }
}
