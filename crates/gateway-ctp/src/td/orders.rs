//! CTP 报单回报：委托回报、成交回报、报单/撤单被拒与路由重建。
//!
//! 重启后本地路由表为空，柜台仍会推回当日委托：`build_order_update`
//! 按 `OrderRef` 找不到路由时走 [`adopt_order`] 重建本地委托并登记路由，
//! 实在缺合约信息的登记进 `untracked` 等对账。

use chrono::NaiveDate;
use yixin_core::{
    Direction, Event, InstrumentId, Money, Offset, Order, OrderId, OrderRequest, OrderStatus,
    OrderType, OrderUpdate, Price, Side, SpecSource, Trade,
};

use super::{TdCtx, TdState, direction_from_ctp, lock, offset_from_ctp, status_from_ctp};
use crate::ffi_td::{self, CtpTradeClient, CtpTradeFill, CtpTradeOrder};

pub(super) unsafe extern "C" fn on_order(
    _client: *mut CtpTradeClient,
    ud: *mut std::ffi::c_void,
    raw: *const CtpTradeOrder,
    _is_last: i32,
) {
    crate::guard_callback("td::on_order", || {
        unsafe { on_order_inner(ud, raw) };
    });
}

unsafe fn on_order_inner(ud: *mut std::ffi::c_void, raw: *const CtpTradeOrder) {
    if raw.is_null() {
        return;
    }
    let ctx = unsafe { &*(ud as *const TdCtx) };
    // SAFETY: raw 由 CTP 在回调期间持有，只读。
    let raw = unsafe { &*raw };
    let Some(update) = build_order_update(raw, ctx) else {
        return;
    };
    {
        let mut st = lock(&ctx.state);
        st.health.note_event(chrono::Local::now().naive_local());
        if let Some(order) = st.orders.get_mut(&update.order_id) {
            order.status = update.status;
            order.filled_qty = update.filled_qty.max(order.filled_qty);
            if update.last_price.is_some() {
                order.avg_fill_price = update.last_price;
            }
            order.updated_at = update.ts;
            order.message = update.message.clone();
        }
    }
    let _ = ctx.tx.send(Event::OrderUpdate(update));
}

pub(super) unsafe extern "C" fn on_fill(
    client: *mut CtpTradeClient,
    ud: *mut std::ffi::c_void,
    raw: *const CtpTradeFill,
    _is_last: i32,
) {
    crate::guard_callback("td::on_fill", || {
        unsafe { on_fill_inner(client, ud, raw) };
    });
}

unsafe fn on_fill_inner(
    client: *mut CtpTradeClient,
    ud: *mut std::ffi::c_void,
    raw: *const CtpTradeFill,
) {
    if raw.is_null() {
        return;
    }
    let ctx = unsafe { &*(ud as *const TdCtx) };
    // SAFETY: raw 由 CTP 在回调期间持有，只读。
    let raw = unsafe { &*raw };
    let instrument = unsafe { ffi_td::fixed_cstr(&raw.instrument_id) };
    let trade_id = unsafe { ffi_td::fixed_cstr(&raw.trade_id) };
    if instrument.is_empty() || trade_id.is_empty() {
        return;
    }
    tracing::info!(
        instrument = %instrument,
        trade_id = %trade_id,
        price = raw.price,
        volume = raw.volume,
        "CTP 成交回报"
    );
    let exchange = unsafe { ffi_td::fixed_cstr(&raw.exchange_id) };
    let order_ref = unsafe { ffi_td::fixed_cstr(&raw.order_ref) };
    let trade_date = unsafe { ffi_td::fixed_cstr(&raw.trade_date) };
    let trade_time = unsafe { ffi_td::fixed_cstr(&raw.trade_time) };
    let instrument_id = InstrumentId::new(exchange.clone(), instrument.as_str());
    let tick = ctx.specs.tick_size(&instrument_id);
    {
        let mut st = lock(&ctx.state);
        let day = NaiveDate::parse_from_str(&trade_date, "%Y%m%d")
            .ok()
            .or_else(|| NaiveDate::parse_from_str(&st.trading_day, "%Y%m%d").ok())
            .unwrap_or_else(|| chrono::Local::now().date_naive());
        let ts = chrono::NaiveTime::parse_from_str(&trade_time, "%H:%M:%S")
            .ok()
            .map(|t| day.and_time(t))
            .unwrap_or_else(|| chrono::Local::now().naive_local());
        let order_id = st.routes.get(&order_ref).copied().unwrap_or(0);
        let direction = direction_from_ctp(raw.direction);
        let offset = offset_from_ctp(raw.offset);
        let price = Price::from_f64(raw.price, tick);
        // 展示口径的手续费/平仓盈亏估算：权威成本以柜台资金回报为准
        // （`sync_from_gateway` 覆盖账户簿，`cost_breakdown` 取柜台基准）。
        let commission = ctx
            .specs
            .spec(&instrument_id)
            .map(|s| s.commission(price, raw.volume as i64, offset, false))
            .unwrap_or(Money::ZERO);
        let mut realized = Money::ZERO;
        if offset.is_close() && raw.volume > 0 {
            // 平多仓对应卖出方向，平空仓对应买入方向。
            let closed_side = if direction == Direction::Buy {
                Side::Short
            } else {
                Side::Long
            };
            let mult = st.multipliers.get(&instrument).copied().unwrap_or(1).max(1) as f64;
            let pos = st
                .positions
                .iter()
                .find(|p| p.instrument == instrument_id && p.side == closed_side);
            if let Some(pos) = pos {
                if pos.avg_price > 0.0 {
                    let diff = if closed_side == Side::Long {
                        raw.price - pos.avg_price
                    } else {
                        pos.avg_price - raw.price
                    };
                    realized = Money::from_yuan(diff * mult * raw.volume as f64);
                }
            }
        }
        // 柜台会在重连后重推成交，按 TradeID 去重。
        st.fills.insert(
            trade_id.clone(),
            Trade {
                id: trade_id.clone(),
                order_id,
                instrument: instrument_id,
                trading_day: day,
                direction,
                offset,
                price,
                qty: raw.volume as i64,
                ts,
                commission,
                realized_pnl: realized,
                combo: None,
                account: String::new(),
                order_ref: order_ref.clone(),
            },
        );
        let now = chrono::Local::now().naive_local();
        st.health.note_event(now);
    }
    // 成交后主动补一次资金/持仓（CTP 不会主动推）。
    unsafe {
        super::query::query_account(client, ctx);
        super::query::query_position(client, ctx);
    }
}

pub(super) unsafe extern "C" fn on_order_insert_err(
    _client: *mut CtpTradeClient,
    ud: *mut std::ffi::c_void,
    error_id: i32,
    error_msg: *const std::ffi::c_char,
    order_ref: *const std::ffi::c_char,
) {
    crate::guard_callback("td::on_order_insert_err", || {
        unsafe { on_order_insert_err_inner(ud, error_id, error_msg, order_ref) };
    });
}

unsafe fn on_order_insert_err_inner(
    ud: *mut std::ffi::c_void,
    error_id: i32,
    error_msg: *const std::ffi::c_char,
    order_ref: *const std::ffi::c_char,
) {
    let ctx = unsafe { &*(ud as *const TdCtx) };
    let (msg, reference) = unsafe { (ffi_td::ptr_cstr(error_msg), ffi_td::ptr_cstr(order_ref)) };
    tracing::error!(error_id, %msg, order_ref = %reference, "CTP 报单被拒");
    {
        let mut st = lock(&ctx.state);
        st.health.note_error(
            chrono::Local::now().naive_local(),
            format!("报单被拒（{error_id}）：{msg}"),
        );
    }
    reject_order(ctx, &reference, error_id, &msg);
}

pub(super) unsafe extern "C" fn on_order_action_err(
    _client: *mut CtpTradeClient,
    ud: *mut std::ffi::c_void,
    error_id: i32,
    error_msg: *const std::ffi::c_char,
    order_ref: *const std::ffi::c_char,
) {
    crate::guard_callback("td::on_order_action_err", || {
        unsafe { on_order_action_err_inner(ud, error_id, error_msg, order_ref) };
    });
}

unsafe fn on_order_action_err_inner(
    ud: *mut std::ffi::c_void,
    error_id: i32,
    error_msg: *const std::ffi::c_char,
    order_ref: *const std::ffi::c_char,
) {
    let ctx = unsafe { &*(ud as *const TdCtx) };
    let (msg, reference) = unsafe { (ffi_td::ptr_cstr(error_msg), ffi_td::ptr_cstr(order_ref)) };
    tracing::error!(error_id, %msg, order_ref = %reference, "CTP 撤单被拒");
    {
        let mut st = lock(&ctx.state);
        st.health.note_error(
            chrono::Local::now().naive_local(),
            format!("撤单被拒（{error_id}）：{msg}"),
        );
    }
}

pub(super) unsafe extern "C" fn on_error(
    _client: *mut CtpTradeClient,
    ud: *mut std::ffi::c_void,
    request_id: i32,
    error_id: i32,
    error_msg: *const std::ffi::c_char,
) {
    crate::guard_callback("td::on_error", || {
        unsafe { on_error_inner(ud, request_id, error_id, error_msg) };
    });
}

unsafe fn on_error_inner(
    ud: *mut std::ffi::c_void,
    request_id: i32,
    error_id: i32,
    error_msg: *const std::ffi::c_char,
) {
    let ctx = unsafe { &*(ud as *const TdCtx) };
    let msg = unsafe { ffi_td::ptr_cstr(error_msg) };
    tracing::error!(request_id, error_id, %msg, "CTP 交易错误回报");
    {
        let mut st = lock(&ctx.state);
        st.health.note_error(
            chrono::Local::now().naive_local(),
            format!("交易错误（{error_id}）：{msg}"),
        );
    }
}

fn reject_order(ctx: &TdCtx, order_ref: &str, error_id: i32, msg: &str) {
    if order_ref.is_empty() {
        return;
    }
    let now = chrono::Local::now().naive_local();
    let mut st = lock(&ctx.state);
    let Some(id) = st.routes.get(order_ref).copied() else {
        return;
    };
    let Some(order) = st.orders.get_mut(&id) else {
        return;
    };
    order.status = OrderStatus::Rejected;
    order.message = Some(format!("{error_id}: {msg}"));
    order.updated_at = now;
    let update = OrderUpdate {
        order_id: id,
        status: OrderStatus::Rejected,
        filled_qty: order.filled_qty,
        last_price: order.avg_fill_price,
        message: order.message.clone(),
        ts: now,
        cancel_rejected: false,
    };
    drop(st);
    let _ = ctx.tx.send(Event::OrderUpdate(update));
}

/// 把柜台查询到、本地却没有路由的委托接管进本地账本。
///
/// 进程重启后 `routes` 是空的，但柜台当天可能仍有挂单。`ReqQryOrder` 会把
/// 它们推回来（同样走 `OnRtnOrder`），这里按回报内容重建一条本地委托并登记
/// 路由，后续状态更新与撤单才能找得到它。
///
/// 返回 `None` 表示回报里缺少合约信息，无法重建。
fn adopt_order(
    st: &mut TdState,
    raw: &CtpTradeOrder,
    order_ref: &str,
    ctx: &TdCtx,
) -> Option<OrderId> {
    let instrument = unsafe { ffi_td::fixed_cstr(&raw.instrument_id) };
    if instrument.is_empty() {
        return None;
    }
    let exchange = unsafe { ffi_td::fixed_cstr(&raw.exchange_id) };
    let instrument_id = InstrumentId::new(exchange, instrument.as_str());
    let tick = ctx.specs.tick_size(&instrument_id);
    let price = (raw.price > 0.0).then(|| Price::from_f64(raw.price, tick));
    let traded = raw.traded as i64;
    let sys_id = unsafe { ffi_td::fixed_cstr(&raw.order_sys_id) };
    let message = unsafe { ffi_td::fixed_cstr(&raw.status_msg) };
    let created_at = parse_order_dt(
        &unsafe { ffi_td::fixed_cstr(&raw.insert_time) },
        &st.trading_day,
    );
    let now = chrono::Local::now().naive_local();

    st.next_id += 1;
    let id = st.next_id;
    st.orders.insert(
        id,
        Order {
            id,
            request: OrderRequest {
                instrument: instrument_id,
                direction: direction_from_ctp(raw.direction),
                offset: offset_from_ctp(raw.offset),
                price,
                stop_price: None,
                trailing_ticks: None,
                valid_until: None,
                qty: raw.volume as i64,
                order_type: if raw.price_type as u8 == b'1' {
                    OrderType::Market
                } else {
                    OrderType::Limit
                },
                combo: None,
                algo: None,
                display_qty: None,
            },
            order_ref: order_ref.to_string(),
            order_sys_id: (!sys_id.is_empty()).then_some(sys_id),
            status: status_from_ctp(raw.status, raw.traded),
            filled_qty: traded,
            // 柜台只给均价字段时先按委托价近似，成交回报会补齐。
            avg_fill_price: if traded > 0 { price } else { None },
            created_at,
            updated_at: now,
            message: (!message.is_empty()).then_some(message),
        },
    );
    st.routes.insert(order_ref.to_string(), id);
    st.untracked.remove(order_ref);
    Some(id)
}

fn build_order_update(raw: &CtpTradeOrder, ctx: &TdCtx) -> Option<OrderUpdate> {
    let order_ref = unsafe { ffi_td::fixed_cstr(&raw.order_ref) };
    if order_ref.is_empty() {
        return None;
    }

    let (id, instrument, trading_day) = {
        let mut st = lock(&ctx.state);
        let existing = st.routes.get(&order_ref).copied();
        let id = match existing {
            Some(id) => id,
            None => match adopt_order(&mut st, raw, &order_ref, ctx) {
                Some(id) => {
                    tracing::info!(
                        %order_ref,
                        order_id = id,
                        "柜台存在本地未跟踪的委托，已重建路由"
                    );
                    id
                }
                None => {
                    // 连合约都拿不到，只能登记待对账。
                    if st.untracked.insert(order_ref.clone()) {
                        tracing::warn!(%order_ref, "无法重建委托路由（缺少合约信息），已登记待对账");
                    }
                    return None;
                }
            },
        };
        let instrument = st.orders.get(&id).map(|o| o.request.instrument.clone());
        (id, instrument, st.trading_day.clone())
    };

    let message = unsafe { ffi_td::fixed_cstr(&raw.status_msg) };
    let sys_id = unsafe { ffi_td::fixed_cstr(&raw.order_sys_id) };
    if !sys_id.is_empty() {
        // 委托号到位后写回本地，撤单优先用它。
        let mut st = lock(&ctx.state);
        if let Some(order) = st.orders.get_mut(&id) {
            order.order_sys_id = Some(sys_id);
        }
    }

    let ts = parse_order_dt(
        &unsafe { ffi_td::fixed_cstr(&raw.update_time) },
        &trading_day,
    );
    let last_price = instrument.and_then(|inst| {
        (raw.price > 0.0).then(|| {
            let tick = ctx.specs.tick_size(&inst);
            Price::from_f64(raw.price, tick)
        })
    });

    Some(OrderUpdate {
        order_id: id,
        status: status_from_ctp(raw.status, raw.traded),
        filled_qty: raw.traded as i64,
        last_price,
        message: (!message.is_empty()).then_some(message),
        ts,
        cancel_rejected: false,
    })
}

/// CTP 时间 "HH:MM:SS" + 交易日在哪一天。
fn parse_order_dt(update_time: &str, trading_day: &str) -> chrono::NaiveDateTime {
    use chrono::{Local, NaiveTime};
    let day = NaiveDate::parse_from_str(trading_day, "%Y%m%d")
        .unwrap_or_else(|_| Local::now().date_naive());
    NaiveTime::parse_from_str(update_time, "%H:%M:%S")
        .ok()
        .map(|t| day.and_time(t))
        .unwrap_or_else(|| Local::now().naive_local())
}
