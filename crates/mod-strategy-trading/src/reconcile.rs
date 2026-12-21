//! 本地账本与柜台账本对账。
//!
//! 断线、丢回报、进程重启都会让两份账本分叉。这里只做「只读比对 + 报告」：
//! 不改单、不补单、不动本地账本——差异必须由人确认后再处理。

use std::collections::HashMap;

use chrono::NaiveDateTime;
use serde::Serialize;
use yixin_core::{Money, Position, Side};
use yixin_engine::LiveSnapshot;
use yixin_gateway_ctp::TdSnapshot;

/// 差异类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ts_rs::TS)]
#[serde(rename_all = "snake_case")]
pub enum DiffKind {
    /// 本地有、柜台没有。
    LocalOnly,
    /// 柜台有、本地没有。
    RemoteOnly,
    /// 两边都有但数量/状态不一致。
    Mismatch,
}

/// 持仓差异。
#[derive(Debug, Clone, Serialize, ts_rs::TS)]
pub struct PositionDiff {
    pub instrument: String,
    #[ts(type = "\"long\" | \"short\"")]
    pub side: &'static str,
    pub local_qty: i64,
    pub remote_qty: i64,
    pub kind: DiffKind,
}

/// 委托差异。
#[derive(Debug, Clone, Serialize, ts_rs::TS)]
pub struct OrderDiff {
    /// 本地/柜台共用的委托编号（CTP 模式下两边同源）。
    pub order_id: u64,
    /// 柜台委托号，便于人工到柜台核对。
    pub order_ref: String,
    /// 本地/柜台状态（snake_case，与前端一致）。
    pub local_status: Option<&'static str>,
    pub remote_status: Option<&'static str>,
    pub kind: DiffKind,
}

/// 对账报告。
#[derive(Debug, Clone, Serialize, ts_rs::TS)]
pub struct ReconcileReport {
    pub ts: NaiveDateTime,
    /// 柜台是否已就绪；未就绪时对账结果仅供参考。
    pub ready: bool,
    pub equity_local: Money,
    pub equity_remote: Money,
    /// 本地 - 柜台。
    pub equity_diff: Money,
    pub position_diffs: Vec<PositionDiff>,
    pub order_diffs: Vec<OrderDiff>,
    /// 柜台回报里出现、本地路由表没有的 `OrderRef`（重启前下的单）。
    pub untracked_order_refs: Vec<String>,
    /// 资金、持仓、委托全部一致且无未跟踪委托。
    pub ok: bool,
}

/// 权益差在 1 元以内视为精度噪声，不计为不一致。
const EQUITY_TOLERANCE_CENTS: i64 = 100;

fn side_key(side: Side) -> &'static str {
    match side {
        Side::Long => "long",
        Side::Short => "short",
    }
}

type PositionKey = (String, Side);

fn position_map(positions: &[Position]) -> HashMap<PositionKey, i64> {
    let mut map: HashMap<PositionKey, i64> = HashMap::new();
    for p in positions {
        if p.qty() == 0 {
            continue;
        }
        *map.entry((p.instrument.to_string(), p.side)).or_default() += p.qty();
    }
    map
}

/// 比对本地快照与柜台快照。
pub fn reconcile(local: &LiveSnapshot, remote: &TdSnapshot) -> ReconcileReport {
    let equity_local = local.account.equity;
    let equity_remote = remote.account.equity;
    let equity_diff = equity_local - equity_remote;

    // 持仓：以「合约 + 方向」为键，两边取并集。
    let local_pos = position_map(&local.positions);
    let remote_pos = position_map(&remote.positions);
    let mut keys: Vec<PositionKey> = local_pos.keys().chain(remote_pos.keys()).cloned().collect();
    keys.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| side_key(a.1).cmp(side_key(b.1))));
    keys.dedup();

    let mut position_diffs = Vec::new();
    for key in &keys {
        let l = local_pos.get(key).copied().unwrap_or(0);
        let r = remote_pos.get(key).copied().unwrap_or(0);
        if l == r {
            continue;
        }
        let kind = if r == 0 {
            DiffKind::LocalOnly
        } else if l == 0 {
            DiffKind::RemoteOnly
        } else {
            DiffKind::Mismatch
        };
        position_diffs.push(PositionDiff {
            instrument: key.0.clone(),
            side: side_key(key.1),
            local_qty: l,
            remote_qty: r,
            kind,
        });
    }

    // 委托：按本地单号匹配。
    //
    // 不能用 `OrderRef`：引擎侧是本地生成的展示串（`format!("{id:06}")`），
    // 与柜台 12 位委托号并不相同；而两边单号在 CTP 模式下同源，是可靠的主键。
    let local_orders: HashMap<u64, &yixin_core::Order> =
        local.orders.iter().map(|o| (o.id, o)).collect();
    let remote_orders: HashMap<u64, &yixin_core::Order> =
        remote.orders.iter().map(|o| (o.id, o)).collect();
    let mut ids: Vec<u64> = local_orders
        .keys()
        .chain(remote_orders.keys())
        .copied()
        .collect();
    ids.sort_unstable();
    ids.dedup();

    let mut order_diffs = Vec::new();
    for id in ids {
        let l = local_orders.get(&id).copied();
        let r = remote_orders.get(&id).copied();
        let kind = match (l, r) {
            (Some(_), None) => DiffKind::LocalOnly,
            (None, Some(_)) => DiffKind::RemoteOnly,
            (Some(l), Some(r)) if l.status != r.status => DiffKind::Mismatch,
            _ => continue,
        };
        order_diffs.push(OrderDiff {
            order_id: id,
            // 柜台委托号更权威，本地侧兜底。
            order_ref: r.or(l).map(|o| o.order_ref.clone()).unwrap_or_default(),
            local_status: l.map(|o| o.status.as_str()),
            remote_status: r.map(|o| o.status.as_str()),
            kind,
        });
    }

    let untracked_order_refs = remote.untracked_order_refs.clone();
    let ok = equity_diff.cents().abs() <= EQUITY_TOLERANCE_CENTS
        && position_diffs.is_empty()
        && order_diffs.is_empty()
        && untracked_order_refs.is_empty();

    ReconcileReport {
        ts: chrono::Local::now().naive_local(),
        ready: remote.health.state.is_ready(),
        equity_local,
        equity_remote,
        equity_diff,
        position_diffs,
        order_diffs,
        untracked_order_refs,
        ok,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yixin_core::OrderStatus;
    use yixin_core::{Account, InstrumentId, Order, OrderRequest, OrderType, Price};

    fn empty_live(equity: Money) -> LiveSnapshot {
        LiveSnapshot {
            strategy_instances: Vec::new(),
            account: Account::new(equity),
            positions: Vec::new(),
            orders: Vec::new(),
            last_prices: HashMap::new(),
            halted: false,
            halt_reason: None,
            trading_day: None,
            trade_count: 0,
            day_pnl: Money::ZERO,
            day_start_equity: equity,
            trades: Vec::new(),
            last_reject: None,
            last_reject_instrument: None,
            alerts: Vec::new(),
            risk_stats: Default::default(),
            equity_curve: Vec::new(),
            position_stops: Vec::new(),
            algos: Vec::new(),
            portfolio_greeks: Vec::new(),
            bar_period: "1m".into(),
            costs: yixin_engine::CostBreakdown {
                commission: Money::ZERO,
                slippage: Money::ZERO,
                realized: Money::ZERO,
                net: Money::ZERO,
                by_product: Vec::new(),
            },
        }
    }

    fn position(id: &str, side: Side, qty: i64) -> Position {
        let mut p = Position::new(id.parse().unwrap(), side);
        p.today_qty = qty;
        p
    }

    fn order(id: u64, order_ref: &str, status: OrderStatus) -> Order {
        let instrument: InstrumentId = "SHFE.rb2601".parse().unwrap();
        Order {
            id,
            request: OrderRequest {
                instrument,
                direction: yixin_core::Direction::Buy,
                offset: yixin_core::Offset::Open,
                price: Some(Price::from_f64(3500.0, 1.0)),
                stop_price: None,
                trailing_ticks: None,
                valid_until: None,
                qty: 1,
                order_type: OrderType::Limit,
                combo: None,
                algo: None,
                display_qty: None,
            },
            order_ref: order_ref.to_string(),
            order_sys_id: None,
            status,
            filled_qty: 0,
            avg_fill_price: None,
            created_at: chrono::Local::now().naive_local(),
            updated_at: chrono::Local::now().naive_local(),
            message: None,
        }
    }

    #[test]
    fn identical_books_are_ok() {
        let mut local = empty_live(Money::from_yuan(100_000.0));
        local.positions = vec![position("SHFE.rb2601", Side::Long, 2)];
        let mut remote = TdSnapshot::empty();
        remote.account = local.account;
        remote.positions = local.positions.clone();
        let report = reconcile(&local, &remote);
        assert!(report.ok, "{:?}", report);
        assert!(report.position_diffs.is_empty());
    }

    #[test]
    fn quantity_mismatch_is_reported() {
        let mut local = empty_live(Money::from_yuan(100_000.0));
        local.positions = vec![position("SHFE.rb2601", Side::Long, 2)];
        let mut remote = TdSnapshot::empty();
        remote.account = local.account;
        remote.positions = vec![position("SHFE.rb2601", Side::Long, 1)];
        let report = reconcile(&local, &remote);
        assert!(!report.ok);
        assert_eq!(report.position_diffs.len(), 1);
        assert_eq!(report.position_diffs[0].kind, DiffKind::Mismatch);
    }

    #[test]
    fn order_status_mismatch_is_reported() {
        let local = {
            let mut l = empty_live(Money::from_yuan(100_000.0));
            // 引擎侧委托号是本地展示串，与柜台 12 位委托号不同，靠单号匹配。
            l.orders = vec![order(1, "000001", OrderStatus::Submitted)];
            l
        };
        let mut remote = TdSnapshot::empty();
        remote.account = local.account;
        remote.orders = vec![order(1, "000000000001", OrderStatus::Filled)];
        let report = reconcile(&local, &remote);
        assert!(!report.ok);
        assert_eq!(report.order_diffs.len(), 1);
        assert_eq!(report.order_diffs[0].kind, DiffKind::Mismatch);
        assert_eq!(report.order_diffs[0].order_id, 1);
        assert_eq!(report.order_diffs[0].order_ref, "000000000001");
        assert_eq!(report.order_diffs[0].remote_status, Some("filled"));
    }

    #[test]
    fn untracked_remote_order_breaks_ok() {
        let local = empty_live(Money::from_yuan(100_000.0));
        let mut remote = TdSnapshot::empty();
        remote.account = local.account;
        remote.untracked_order_refs = vec!["000000000009".into()];
        let report = reconcile(&local, &remote);
        assert!(!report.ok);
        assert_eq!(report.untracked_order_refs.len(), 1);
    }

    #[test]
    fn local_only_position_is_reported() {
        let mut local = empty_live(Money::from_yuan(100_000.0));
        local.positions = vec![position("SHFE.rb2601", Side::Long, 2)];
        let mut remote = TdSnapshot::empty();
        remote.account = local.account;
        let report = reconcile(&local, &remote);
        assert!(!report.ok);
        assert_eq!(report.position_diffs.len(), 1);
        assert_eq!(report.position_diffs[0].kind, DiffKind::LocalOnly);
        assert_eq!(report.position_diffs[0].local_qty, 2);
        assert_eq!(report.position_diffs[0].remote_qty, 0);
    }

    #[test]
    fn remote_only_position_is_reported() {
        let local = empty_live(Money::from_yuan(100_000.0));
        let mut remote = TdSnapshot::empty();
        remote.account = local.account;
        remote.positions = vec![position("SHFE.cu2602", Side::Short, 3)];
        let report = reconcile(&local, &remote);
        assert!(!report.ok);
        assert_eq!(report.position_diffs.len(), 1);
        assert_eq!(report.position_diffs[0].kind, DiffKind::RemoteOnly);
        assert_eq!(report.position_diffs[0].remote_qty, 3);
    }

    #[test]
    fn zero_qty_positions_are_ignored() {
        // 已平仓的零手数持仓两边都不应计差异。
        let mut local = empty_live(Money::from_yuan(100_000.0));
        local.positions = vec![position("SHFE.rb2601", Side::Long, 0)];
        let mut remote = TdSnapshot::empty();
        remote.account = local.account;
        remote.positions = vec![position("SHFE.rb2601", Side::Long, 0)];
        let report = reconcile(&local, &remote);
        assert!(report.ok, "{:?}", report);
        assert!(report.position_diffs.is_empty());
    }

    #[test]
    fn equity_within_tolerance_is_ok() {
        // 1 元以内视为精度噪声：99 分差异不算不一致。
        let local = empty_live(Money::from_yuan(100_000.0));
        let mut remote = TdSnapshot::empty();
        remote.account = Account::new(Money(100_000_00 - 99));
        let report = reconcile(&local, &remote);
        assert!(report.ok, "{:?}", report);
        assert_eq!(report.equity_diff.cents(), 99);
    }

    #[test]
    fn equity_beyond_tolerance_breaks_ok() {
        // 超过 1 元容差（101 分）必须报不一致。
        let local = empty_live(Money::from_yuan(100_000.0));
        let mut remote = TdSnapshot::empty();
        remote.account = Account::new(Money(100_000_00 - 101));
        let report = reconcile(&local, &remote);
        assert!(!report.ok);
        assert_eq!(report.equity_diff.cents(), 101);
    }

    #[test]
    fn order_only_on_one_side_is_reported() {
        // 本地有、柜台没有 → LocalOnly；反过来 → RemoteOnly。
        let mut local = empty_live(Money::from_yuan(100_000.0));
        local.orders = vec![order(1, "000001", OrderStatus::Submitted)];
        let mut remote = TdSnapshot::empty();
        remote.account = local.account;
        remote.orders = vec![order(2, "000000000002", OrderStatus::Filled)];
        let report = reconcile(&local, &remote);
        assert!(!report.ok);
        assert_eq!(report.order_diffs.len(), 2);
        let local_only = report
            .order_diffs
            .iter()
            .find(|d| d.order_id == 1)
            .expect("本地单号 1 应有差异");
        assert_eq!(local_only.kind, DiffKind::LocalOnly);
        assert_eq!(local_only.local_status, Some("submitted"));
        assert_eq!(local_only.remote_status, None);
        let remote_only = report
            .order_diffs
            .iter()
            .find(|d| d.order_id == 2)
            .expect("柜台单号 2 应有差异");
        assert_eq!(remote_only.kind, DiffKind::RemoteOnly);
        assert_eq!(remote_only.order_ref, "000000000002");
    }

    #[test]
    fn ready_flag_follows_gateway_health() {
        // 柜台未就绪时对账结果仅供参考，ready 必须如实反映。
        let local = empty_live(Money::from_yuan(100_000.0));
        let mut remote = TdSnapshot::empty();
        remote.account = local.account;
        assert!(!reconcile(&local, &remote).ready);
        remote.health.set_state(
            yixin_gateway_ctp::GatewaySessionState::Ready,
            chrono::Local::now().naive_local(),
        );
        assert!(reconcile(&local, &remote).ready);
    }
}
