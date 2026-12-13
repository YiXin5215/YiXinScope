//! 持仓：按「合约 + 多空」维度，区分今仓/昨仓（CTP 语义）。

use serde::{Deserialize, Serialize};

use crate::instrument::InstrumentId;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ts_rs::TS)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Long,
    Short,
}

impl Side {
    pub fn sign(self) -> i64 {
        match self {
            Side::Long => 1,
            Side::Short => -1,
        }
    }

    pub fn opposite(self) -> Side {
        match self {
            Side::Long => Side::Short,
            Side::Short => Side::Long,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ts_rs::TS)]
pub struct Position {
    #[ts(type = "string")]
    pub instrument: InstrumentId,
    pub side: Side,
    /// 今仓手数（当日开仓未平部分）。
    pub today_qty: i64,
    /// 昨仓手数。
    pub yesterday_qty: i64,
    /// 开仓均价（实际价格，仅用于成本展示与盈亏计算）。
    pub avg_price: f64,
    /// 占用保证金（分）。
    pub margin: crate::money::Money,
    /// 柜台浮动盈亏（分）；模拟盘为 0，由前端按最新价计算。
    #[serde(default)]
    pub float_pnl: crate::money::Money,
}

impl Position {
    pub fn new(instrument: InstrumentId, side: Side) -> Self {
        Position {
            instrument,
            side,
            today_qty: 0,
            yesterday_qty: 0,
            avg_price: 0.0,
            margin: crate::money::Money::ZERO,
            float_pnl: crate::money::Money::ZERO,
        }
    }

    pub fn qty(&self) -> i64 {
        self.today_qty + self.yesterday_qty
    }

    pub fn is_empty(&self) -> bool {
        self.qty() == 0
    }

    /// 加仓：更新加权均价（均价用实际价格，保留浮点仅用于成本）。
    pub fn add(&mut self, qty: i64, price: f64) {
        debug_assert!(qty > 0);
        let old = self.qty();
        let new_qty = old + qty;
        if new_qty > 0 {
            self.avg_price = (self.avg_price * old as f64 + price * qty as f64) / new_qty as f64;
        }
        self.today_qty += qty;
    }

    /// 按「先平今、后平昨」或指定方向减仓，返回 (平今手数, 平昨手数)。
    /// 数量不足时返回 `None`，调用方应先校验。
    pub fn reduce(&mut self, qty: i64, prefer_today: bool) -> Option<(i64, i64)> {
        if qty <= 0 || qty > self.qty() {
            return None;
        }
        let (from_today, from_yesterday);
        let mut left = qty;
        if prefer_today {
            from_today = left.min(self.today_qty);
            self.today_qty -= from_today;
            left -= from_today;
            from_yesterday = left.min(self.yesterday_qty);
            self.yesterday_qty -= from_yesterday;
        } else {
            from_yesterday = left.min(self.yesterday_qty);
            self.yesterday_qty -= from_yesterday;
            left -= from_yesterday;
            from_today = left.min(self.today_qty);
            self.today_qty -= from_today;
        }
        Some((from_today, from_yesterday))
    }

    /// 结算：今仓转昨仓。
    pub fn settle(&mut self) {
        self.yesterday_qty += self.today_qty;
        self.today_qty = 0;
    }

    /// 按最新价计算浮动盈亏（分）。
    pub fn unrealized_cents(&self, last_price: f64, multiplier: i64) -> i64 {
        let diff = (last_price - self.avg_price) * self.side.sign() as f64;
        (diff * multiplier as f64 * self.qty() as f64 * 100.0).round() as i64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pos() -> Position {
        Position::new(InstrumentId::new("SHFE", "rb2601"), Side::Long)
    }

    #[test]
    fn add_updates_weighted_avg() {
        let mut p = pos();
        p.add(2, 3000.0);
        p.add(1, 3030.0);
        assert_eq!(p.yesterday_qty, 0);
        assert_eq!(p.today_qty, 3);
        assert!((p.avg_price - 3010.0).abs() < 1e-9);
    }

    #[test]
    fn reduce_today_first() {
        let mut p = pos();
        p.add(3, 3000.0);
        p.settle();
        p.add(2, 3100.0);
        let (t, y) = p.reduce(3, true).unwrap();
        assert_eq!((t, y), (2, 1));
        assert_eq!(p.qty(), 2);
        assert_eq!(p.yesterday_qty, 2);
    }

    #[test]
    fn reduce_rejects_over_close() {
        let mut p = pos();
        p.add(1, 3000.0);
        assert!(p.reduce(2, true).is_none());
        assert!(p.reduce(0, true).is_none());
    }

    #[test]
    fn short_unrealized() {
        let mut p = Position::new(InstrumentId::new("SHFE", "rb2601"), Side::Short);
        p.add(2, 3000.0);
        // 价格跌到 2900：空头盈利 100*10*2 = 2000 元
        assert_eq!(p.unrealized_cents(2900.0, 10), 200_000);
    }
}
