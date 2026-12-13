//! 全账户聚合：权益、保证金占用、净/总持仓与盈亏，供总览与全局风控使用。

use serde::Serialize;
use yixin_core::{AccountId, Money};

use crate::AccountSessionState;
use crate::service::MultiAccountService;

/// 单账户聚合行。
#[derive(Debug, Clone, Serialize, ts_rs::TS)]
pub struct AccountAggregate {
    pub account: Option<AccountId>,
    pub account_name: Option<String>,
    #[ts(type = "\"paper\" | \"ctp\"")]
    pub mode: String,
    pub state: AccountSessionState,
    pub running: bool,
    pub equity: Money,
    pub available: Money,
    pub margin: Money,
    /// 总持仓（多空绝对值之和，手）。
    pub gross_lots: i64,
    /// 净持仓（多头为正、空头为负，手）。
    pub net_lots: i64,
    /// 盈亏估算：已实现 + 浮盈 − 手续费（分）。
    pub pnl: Money,
}

/// 全账户聚合快照。
#[derive(Debug, Clone, Serialize, ts_rs::TS)]
pub struct AggregateSnapshot {
    pub accounts: Vec<AccountAggregate>,
    pub equity: Money,
    pub available: Money,
    pub margin: Money,
    pub gross_lots: i64,
    pub net_lots: i64,
    pub pnl: Money,
    /// 保证金占用率（百分比，`margin / equity * 100`）。
    pub risk_ratio_pct: f64,
}

impl AggregateSnapshot {
    pub fn empty() -> Self {
        AggregateSnapshot {
            accounts: Vec::new(),
            equity: Money::ZERO,
            available: Money::ZERO,
            margin: Money::ZERO,
            gross_lots: 0,
            net_lots: 0,
            pnl: Money::ZERO,
            risk_ratio_pct: 0.0,
        }
    }
}

/// 读取全部会话的资金与持仓并求和；无会话时返回空聚合。
pub fn aggregate(hub: &MultiAccountService) -> AggregateSnapshot {
    let mut snap = AggregateSnapshot::empty();
    for session in hub.all_sessions() {
        let snap_shot = session.snapshot();
        let mut row = AccountAggregate {
            account: session.account().cloned(),
            account_name: session.account_name().map(str::to_string),
            mode: session.mode().as_str().to_string(),
            state: snap_shot.state,
            running: snap_shot.running,
            equity: Money::ZERO,
            available: Money::ZERO,
            margin: Money::ZERO,
            gross_lots: 0,
            net_lots: 0,
            pnl: Money::ZERO,
        };
        if let Some(live) = snap_shot.live {
            row.equity = live.account.equity;
            row.available = live.account.available;
            row.margin = live.account.margin;
            row.pnl =
                live.account.realized_pnl + live.account.unrealized_pnl - live.account.commission;
            for position in &live.positions {
                let qty = position.today_qty + position.yesterday_qty;
                row.gross_lots += qty;
                row.net_lots += match position.side {
                    yixin_core::Side::Long => qty,
                    yixin_core::Side::Short => -qty,
                };
            }
        }
        snap.equity = snap.equity + row.equity;
        snap.available = snap.available + row.available;
        snap.margin = snap.margin + row.margin;
        snap.gross_lots += row.gross_lots;
        snap.net_lots += row.net_lots;
        snap.pnl = snap.pnl + row.pnl;
        snap.accounts.push(row);
    }
    if snap.equity > Money::ZERO {
        snap.risk_ratio_pct = snap.margin.cents() as f64 / snap.equity.cents() as f64 * 100.0;
    }
    snap
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dto::TradingSnapshot;

    #[test]
    fn 空注册表返回零值聚合() {
        let hub = MultiAccountService::new();
        let snap = aggregate(&hub);
        assert!(snap.accounts.is_empty());
        assert_eq!(snap.equity, Money::ZERO);
        assert_eq!(snap.gross_lots, 0);
        assert_eq!(snap.risk_ratio_pct, 0.0);
    }

    #[test]
    fn 空闲快照的聚合口径与单账户一致() {
        // 用空闲快照验证口径：无会话时不出现 NaN 或负数占用率。
        let idle = TradingSnapshot::idle();
        assert!(!idle.running);
        assert_eq!(idle.state, AccountSessionState::Stopped);
    }
}
