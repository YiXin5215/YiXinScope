//! CTP 交易会话：连接/断开、客户端认证、登录、结算单确认。
//!
//! 回调只做状态迁移与日志；重发请求由快照轮询（心跳）按退避触发，
//! 不在回调线程里直接补发（柜台对刚登录就发的请求常不响应）。

use super::{LOGIN_SILENCE_MS, QueryGate, TdCtx, TdState, cb_cstr, lock, now_ms};
use crate::ffi_td::{self, CtpTradeClient};

pub(super) unsafe extern "C" fn on_connected(
    client: *mut CtpTradeClient,
    ud: *mut std::ffi::c_void,
) {
    crate::guard_callback("td::on_connected", || {
        unsafe { on_connected_inner(client, ud) };
    });
}

unsafe fn on_connected_inner(client: *mut CtpTradeClient, ud: *mut std::ffi::c_void) {
    let ctx = unsafe { &*(ud as *const TdCtx) };
    tracing::info!("CTP 交易前置已连接");
    let needs_auth = ctx.cfg.needs_auth();
    {
        let mut st = lock(&ctx.state);
        st.logged_in = false;
        st.settle_confirmed = false;
        st.pending_positions.clear();
        // 新会话重新补齐委托/成交，不受上一会话的节流影响。
        st.orders_query_ms = 0;
        st.trades_query_ms = 0;
        st.login_attempt_ms = now_ms();
        st.login_failures = 0;
        st.query_step = 0;
        st.last_query_ms = 0;
        let now = chrono::Local::now().naive_local();
        let next = if needs_auth {
            crate::health::GatewaySessionState::Authenticating
        } else {
            crate::health::GatewaySessionState::LoggingIn
        };
        st.health.set_state(next, now);
        st.health.note_event(now);
    }
    *lock(&ctx.qry) = QueryGate::default();
    if needs_auth {
        unsafe { authenticate(client, ctx) };
    } else {
        unsafe { login(client, ctx) };
    }
}

pub(super) unsafe extern "C" fn on_disconnected(
    _client: *mut CtpTradeClient,
    ud: *mut std::ffi::c_void,
    reason: i32,
) {
    crate::guard_callback("td::on_disconnected", || {
        unsafe { on_disconnected_inner(ud, reason) };
    });
}

unsafe fn on_disconnected_inner(ud: *mut std::ffi::c_void, reason: i32) {
    let ctx = unsafe { &*(ud as *const TdCtx) };
    tracing::warn!(reason, "CTP 交易前置断开，SDK 将自动重连");
    {
        let mut st = lock(&ctx.state);
        st.logged_in = false;
        st.settle_confirmed = false;
        st.pending_positions.clear();
        // 新会话重新补齐委托/成交，不受上一会话的节流影响。
        st.orders_query_ms = 0;
        st.trades_query_ms = 0;
        st.login_attempt_ms = now_ms();
        st.login_failures = 0;
        st.query_step = 0;
        st.last_query_ms = 0;
        let now = chrono::Local::now().naive_local();
        st.health
            .note_error(now, format!("前置断开（reason={reason}）"));
        st.health
            .set_state(crate::health::GatewaySessionState::Disconnected, now);
        // 事件表带上断开原因，界面截图即证据；同状态重入时 set_state 不记事件，
        // 用时间戳判一下，避免把原因写在旧条目上。
        if st.health.events.last().is_some_and(|e| e.ts == now) {
            st.health
                .annotate_last_event(format!("前置断开（reason={reason}）"));
        }
    }
    *lock(&ctx.qry) = QueryGate::default();
}

pub(super) unsafe extern "C" fn on_authenticate(
    client: *mut CtpTradeClient,
    ud: *mut std::ffi::c_void,
    error_id: i32,
    error_msg: *const std::ffi::c_char,
) {
    crate::guard_callback("td::on_authenticate", || {
        unsafe { on_authenticate_inner(client, ud, error_id, error_msg) };
    });
}

unsafe fn on_authenticate_inner(
    client: *mut CtpTradeClient,
    ud: *mut std::ffi::c_void,
    error_id: i32,
    error_msg: *const std::ffi::c_char,
) {
    let ctx = unsafe { &*(ud as *const TdCtx) };
    let msg = unsafe { ffi_td::ptr_cstr(error_msg) };
    if error_id != 0 {
        tracing::warn!(error_id, %msg, "客户端认证未通过，仍尝试登录");
    }
    unsafe { login(client, ctx) };
}

pub(super) unsafe extern "C" fn on_login(
    _client: *mut CtpTradeClient,
    ud: *mut std::ffi::c_void,
    error_id: i32,
    error_msg: *const std::ffi::c_char,
    trading_day: *const std::ffi::c_char,
    front_id: i32,
    session_id: i32,
) {
    crate::guard_callback("td::on_login", || {
        unsafe { on_login_inner(ud, error_id, error_msg, trading_day, front_id, session_id) };
    });
}

unsafe fn on_login_inner(
    ud: *mut std::ffi::c_void,
    error_id: i32,
    error_msg: *const std::ffi::c_char,
    trading_day: *const std::ffi::c_char,
    front_id: i32,
    session_id: i32,
) {
    let ctx = unsafe { &*(ud as *const TdCtx) };
    let (msg, day) = unsafe { (ffi_td::ptr_cstr(error_msg), ffi_td::ptr_cstr(trading_day)) };
    if error_id != 0 {
        tracing::error!(error_id, %msg, "CTP 交易登录失败");
        let mut st = lock(&ctx.state);
        let now = chrono::Local::now().naive_local();
        st.login_failures = st.login_failures.saturating_add(1);
        st.login_attempt_ms = now_ms();
        st.health
            .note_error(now, format!("登录失败（{error_id}）：{msg}（将自动重试）"));
        st.health
            .set_state(crate::health::GatewaySessionState::LoggingIn, now);
        return;
    }
    {
        let mut st = lock(&ctx.state);
        st.logged_in = true;
        st.settle_confirmed = false;
        st.login_failures = 0;
        st.trading_day = day.clone();
        st.front_id = front_id;
        st.session_id = session_id;
        // 不在登录回调里直接发结算确认：CTP 对回调线程内刚登录就发出的请求
        // 常返回「未登录/未就绪」且不给应答，界面就会永远停在结算确认。
        // 置 0 后由下一次心跳 tick 发送。
        st.settle_attempt_ms = 0;
        // 登录后由心跳里的查询泵依次补查，游标归位。
        st.query_step = 0;
        st.last_query_ms = 0;
        let now = chrono::Local::now().naive_local();
        st.health
            .set_state(crate::health::GatewaySessionState::Settling, now);
        st.health.note_event(now);
        st.health.last_error = None;
    }
    tracing::info!(trading_day = %day, front_id, session_id, "CTP 交易登录成功");
}

pub(super) unsafe extern "C" fn on_settle_confirm(
    _client: *mut CtpTradeClient,
    ud: *mut std::ffi::c_void,
    error_id: i32,
    error_msg: *const std::ffi::c_char,
) {
    crate::guard_callback("td::on_settle_confirm", || {
        unsafe { on_settle_confirm_inner(ud, error_id, error_msg) };
    });
}

unsafe fn on_settle_confirm_inner(
    ud: *mut std::ffi::c_void,
    error_id: i32,
    error_msg: *const std::ffi::c_char,
) {
    let ctx = unsafe { &*(ud as *const TdCtx) };
    let msg = unsafe { ffi_td::ptr_cstr(error_msg) };
    if error_id != 0 {
        tracing::warn!(error_id, %msg, "结算单确认返回错误，仍继续查询");
    }
    {
        let mut st = lock(&ctx.state);
        st.settle_confirmed = true;
        // 在回调里直接发查询容易被柜台丢弃，交给心跳里的查询泵。
        st.query_step = 0;
        st.last_query_ms = 0;
        let now = chrono::Local::now().naive_local();
        st.health
            .set_state(crate::health::GatewaySessionState::Ready, now);
        st.health.note_event(now);
        if error_id != 0 {
            st.health
                .note_error(now, format!("结算确认（{error_id}）：{msg}"));
        }
    }
    tracing::info!("CTP 结算单已确认，可以报单");
}

/* ------------------------------ 请求封装 ------------------------------ */

pub(super) unsafe fn login(client: *mut CtpTradeClient, ctx: &TdCtx) -> i32 {
    let broker = cb_cstr(&ctx.cfg.broker_id);
    let user = cb_cstr(&ctx.cfg.user_id);
    let pwd = cb_cstr(&ctx.cfg.password);
    let info = cb_cstr(&ctx.cfg.product_info);
    let ret = unsafe {
        ffi_td::ctp_trade_req_login(
            client,
            broker.as_ptr(),
            user.as_ptr(),
            pwd.as_ptr(),
            info.as_ptr(),
        )
    };
    if ret <= 0 {
        tracing::error!(ret, "ReqUserLogin 调用失败");
    }
    ret
}

/// 是否需要重发登录：已登录或在非连接态都不重试；
/// 明确失败后按 3s/6s/12s 退避，无响应超过 [`LOGIN_SILENCE_MS`] 也重发。
pub(super) fn login_due(st: &TdState) -> bool {
    if st.logged_in || !st.health.state.is_connecting() {
        return false;
    }
    let delay = if st.login_failures == 0 {
        LOGIN_SILENCE_MS
    } else {
        (3_000u64 << (st.login_failures.min(3) - 1)).min(15_000)
    };
    now_ms().saturating_sub(st.login_attempt_ms) >= delay
}

pub(super) unsafe fn settle_confirm(client: *mut CtpTradeClient, ctx: &TdCtx) -> i32 {
    let broker = cb_cstr(&ctx.cfg.broker_id);
    let investor = cb_cstr(ctx.cfg.investor_id());
    let ret =
        unsafe { ffi_td::ctp_trade_req_settle_confirm(client, broker.as_ptr(), investor.as_ptr()) };
    if ret <= 0 {
        tracing::error!(ret, "ReqSettlementInfoConfirm 调用失败");
    }
    ret
}

unsafe fn authenticate(client: *mut CtpTradeClient, ctx: &TdCtx) {
    let broker = cb_cstr(&ctx.cfg.broker_id);
    let user = cb_cstr(&ctx.cfg.user_id);
    let app = cb_cstr(&ctx.cfg.app_id);
    let auth = cb_cstr(&ctx.cfg.auth_code);
    let info = cb_cstr(&ctx.cfg.product_info);
    let ret = unsafe {
        ffi_td::ctp_trade_req_authenticate(
            client,
            broker.as_ptr(),
            user.as_ptr(),
            app.as_ptr(),
            auth.as_ptr(),
            info.as_ptr(),
        )
    };
    if ret <= 0 {
        tracing::error!(ret, "ReqAuthenticate 调用失败");
    }
}
