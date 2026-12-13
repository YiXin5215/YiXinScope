//! 账户资金快照。
//!
//! 口径（与期货公司结算单一致）：
//! - `balance`  = 初始资金 + 已实现盈亏 - 手续费（不含浮盈）
//! - `equity`   = `balance` + 浮动盈亏（动态权益）
//! - `available`= `equity` - 保证金占用 - 冻结资金

use serde::{Deserialize, Serialize};

use crate::money::Money;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
pub struct Account {
    pub initial_balance: Money,
    pub balance: Money,
    pub realized_pnl: Money,
    pub unrealized_pnl: Money,
    pub commission: Money,
    pub slippage: Money,
    pub margin: Money,
    /// 已计入权益但不可动用的资金（如期权买方持有的权利金市值）。
    ///
    /// 与 `margin` 严格区分：保证金才是风控的「占用率」分子；冻结只是
    /// 「这笔钱在持仓里、必须先平仓才能拿回来」，不参与保证金占用率。
    /// 旧版本落盘的持仓快照没有这个字段，反序列化时按 0 补齐。
    #[serde(default)]
    pub frozen: Money,
    pub equity: Money,
    pub available: Money,
}

impl Account {
    pub fn new(initial: Money) -> Self {
        Account {
            initial_balance: initial,
            balance: initial,
            realized_pnl: Money::ZERO,
            unrealized_pnl: Money::ZERO,
            commission: Money::ZERO,
            slippage: Money::ZERO,
            margin: Money::ZERO,
            frozen: Money::ZERO,
            equity: initial,
            available: initial,
        }
    }

    /// 动态权益重算：balance + 浮盈。
    pub fn recompute_equity(&mut self) {
        self.equity = self.balance + self.unrealized_pnl;
        self.available = self.equity - self.margin - self.frozen;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equity_and_available() {
        let mut a = Account::new(Money::from_yuan(1_000_000.0));
        a.realized_pnl = Money::from_yuan(5_000.0);
        a.commission = Money::from_yuan(120.0);
        a.balance = a.initial_balance + a.realized_pnl - a.commission;
        a.unrealized_pnl = Money::from_yuan(-2_000.0);
        a.margin = Money::from_yuan(80_000.0);
        a.recompute_equity();
        assert_eq!(a.equity, Money::from_yuan(1_002_880.0));
        assert_eq!(a.available, Money::from_yuan(922_880.0));
    }

    #[test]
    fn frozen_asset_reduces_available_but_not_margin() {
        // 期权买方：权利金市值计入权益但也冻结，可用资金只剩现金。
        let mut a = Account::new(Money::from_yuan(2_188.0));
        a.frozen = Money::from_yuan(2_100.0);
        a.recompute_equity();
        assert_eq!(a.equity, Money::from_yuan(2_188.0));
        assert_eq!(a.margin, Money::ZERO, "买方不占保证金，占用率才会归零");
        assert_eq!(a.available, Money::from_yuan(88.0));
    }
}
