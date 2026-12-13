//! CTP 交易 bridge 的 Rust FFI 声明。
//!
//! 这里的每个结构都必须与 `bridge/ctp_trade_bridge.h` 中的 C 结构**字段顺序、
//! 类型、数组长度完全一致**，否则会读到错位的内存。文件末尾有布局守卫测试。

#![allow(non_camel_case_types)]

use std::os::raw::{c_char, c_void};

// 定长字符数组 / C 字符串转换只实现一份，行情与交易共用，避免两边漂移。
pub use crate::ffi_md::{fixed_cstr, ptr_cstr};

/// `status_msg` / `error_msg` 的定长（与 C 侧 `CTP_TRADE_TEXT_LEN` 一致）。
pub const CTP_TRADE_TEXT_LEN: usize = 81;

/// 委托回报，对应 C 侧 `CtpTradeOrder`。
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CtpTradeOrder {
    pub order_ref: [c_char; 13],
    pub order_sys_id: [c_char; 21],
    pub exchange_id: [c_char; 16],
    pub instrument_id: [c_char; 32],
    pub insert_time: [c_char; 16],
    pub update_time: [c_char; 16],
    pub cancel_time: [c_char; 16],
    pub status_msg: [c_char; CTP_TRADE_TEXT_LEN],

    pub direction: i8,
    pub offset: i8,
    pub price_type: i8,
    pub status: i8,

    pub volume: i32,
    pub traded: i32,
    pub front_id: i32,
    pub session_id: i32,

    pub price: f64,
}

/// 成交回报，对应 C 侧 `CtpTradeFill`。
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CtpTradeFill {
    pub trade_id: [c_char; 21],
    pub order_sys_id: [c_char; 21],
    pub order_ref: [c_char; 13],
    pub exchange_id: [c_char; 16],
    pub instrument_id: [c_char; 32],
    pub trade_date: [c_char; 9],
    pub trade_time: [c_char; 9],

    pub direction: i8,
    pub offset: i8,

    pub volume: i32,
    pub price: f64,
}

/// 资金账户，对应 C 侧 `CtpTradeAccount`。
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CtpTradeAccount {
    pub trading_day: [c_char; 9],
    /// 资金账号：同一投资者可能挂多个资金账户（主账户/附属账户）。
    pub account_id: [c_char; 16],
    /// 币种：多币种柜台每个币种一条记录，人民币为 "CNY"。
    pub currency_id: [c_char; 4],

    pub balance: f64,
    pub available: f64,
    pub curr_margin: f64,
    pub frozen_margin: f64,
    pub frozen_cash: f64,
    pub frozen_commission: f64,
    pub commission: f64,
    pub close_profit: f64,
    pub position_profit: f64,
    pub pre_balance: f64,
    pub deposit: f64,
    pub withdraw: f64,
}

/// 持仓，对应 C 侧 `CtpTradePosition`。
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CtpTradePosition {
    pub instrument_id: [c_char; 32],
    pub exchange_id: [c_char; 16],

    /// `'1'` 净 / `'2'` 多头 / `'3'` 空头。
    pub posi_direction: i8,
    pub reserve: i8,

    pub position: i32,
    pub yd_position: i32,
    pub today_position: i32,

    pub position_cost: f64,
    pub open_cost: f64,
    pub position_profit: f64,
    pub use_margin: f64,
}

/// 合约信息，对应 C 侧 `CtpTradeInstrument`。
///
/// 持仓查询不返回合约乘数，这里从 `ReqQryInstrument` 单独取回来缓存。
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CtpTradeInstrument {
    pub instrument_id: [c_char; 32],
    pub exchange_id: [c_char; 16],
    /// 标的期货合约；期货为空。
    pub underlying_instr_id: [c_char; 32],
    /// 到期日 `YYYYMMDD`；期货为空。
    pub expire_date: [c_char; 9],

    /// `'1'` 期货、`'2'` 期权。
    pub product_class: i8,
    /// `'1'` 看涨、`'2'` 看跌。
    pub options_type: i8,
    pub is_trading: i8,
    pub reserve: i8,

    /// 合约乘数；`<= 0` 表示无效（查询结束包是全零结构）。
    pub volume_multiple: i32,
    /// 最小变动价位。
    pub price_tick: f64,
    /// 行权价；期货为 0。
    pub strike_price: f64,
}

/// 不透明句柄，永远通过指针使用。
#[repr(C)]
pub struct CtpTradeClient {
    _private: [u8; 0],
}

macro_rules! cb_aliases {
    ($($name:ident : fn($($arg:ty),*)),* $(,)?) => {
        $(
            pub type $name = Option<unsafe extern "C" fn($($arg),*)>;
        )*
    };
}

cb_aliases! {
    CbTradeConnected: fn(*mut CtpTradeClient, *mut c_void),
    CbTradeDisconnected: fn(*mut CtpTradeClient, *mut c_void, i32),
    CbTradeAuthenticate: fn(*mut CtpTradeClient, *mut c_void, i32, *const c_char),
    CbTradeLogin: fn(*mut CtpTradeClient, *mut c_void, i32, *const c_char, *const c_char, i32, i32),
    CbTradeSettleConfirm: fn(*mut CtpTradeClient, *mut c_void, i32, *const c_char),
    CbTradeOrder: fn(*mut CtpTradeClient, *mut c_void, *const CtpTradeOrder, i32),
    CbTradeFill: fn(*mut CtpTradeClient, *mut c_void, *const CtpTradeFill, i32),
    CbTradeAccount: fn(*mut CtpTradeClient, *mut c_void, *const CtpTradeAccount, i32),
    CbTradePosition: fn(*mut CtpTradeClient, *mut c_void, *const CtpTradePosition, i32),
    CbTradeInstrument: fn(*mut CtpTradeClient, *mut c_void, *const CtpTradeInstrument, i32),
    CbTradeOrderErr: fn(*mut CtpTradeClient, *mut c_void, i32, *const c_char, *const c_char),
    CbTradeError: fn(*mut CtpTradeClient, *mut c_void, i32, i32, *const c_char),
}

/// 回调表，字段顺序必须与 C 侧 `CtpTradeCallbacks` 一致。
#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub struct CtpTradeCallbacks {
    pub on_connected: CbTradeConnected,
    pub on_disconnected: CbTradeDisconnected,
    pub on_authenticate: CbTradeAuthenticate,
    pub on_login: CbTradeLogin,
    pub on_settle_confirm: CbTradeSettleConfirm,
    pub on_order: CbTradeOrder,
    pub on_fill: CbTradeFill,
    pub on_account: CbTradeAccount,
    pub on_position: CbTradePosition,
    pub on_instrument: CbTradeInstrument,
    pub on_order_insert_err: CbTradeOrderErr,
    pub on_order_action_err: CbTradeOrderErr,
    pub on_error: CbTradeError,
}

unsafe extern "C" {
    pub fn ctp_trade_create(flow_path: *const c_char, production_mode: i32) -> *mut CtpTradeClient;

    pub fn ctp_trade_set_callbacks(
        client: *mut CtpTradeClient,
        ud: *mut c_void,
        cbs: *const CtpTradeCallbacks,
    );

    pub fn ctp_trade_register_front(client: *mut CtpTradeClient, front_addr: *const c_char);

    pub fn ctp_trade_init(client: *mut CtpTradeClient);

    // 刻意不声明 `ctp_trade_join`：它只能在 `Release` 之前调用，`Release` 之后
    // 再 `Join` 会在 CTP 网络层崩溃（详见 ctp_trade_bridge.cpp 的注释）。
    // 关闭路径只走 `ctp_trade_release`，从 API 层面杜绝误用。
    pub fn ctp_trade_release(client: *mut CtpTradeClient);

    pub fn ctp_trade_req_authenticate(
        client: *mut CtpTradeClient,
        broker_id: *const c_char,
        user_id: *const c_char,
        app_id: *const c_char,
        auth_code: *const c_char,
        product_info: *const c_char,
    ) -> i32;

    pub fn ctp_trade_req_login(
        client: *mut CtpTradeClient,
        broker_id: *const c_char,
        user_id: *const c_char,
        password: *const c_char,
        product_info: *const c_char,
    ) -> i32;

    pub fn ctp_trade_req_settle_confirm(
        client: *mut CtpTradeClient,
        broker_id: *const c_char,
        investor_id: *const c_char,
    ) -> i32;

    #[allow(clippy::too_many_arguments)]
    pub fn ctp_trade_req_order_insert(
        client: *mut CtpTradeClient,
        order_ref: *const c_char,
        broker_id: *const c_char,
        investor_id: *const c_char,
        exchange_id: *const c_char,
        instrument_id: *const c_char,
        direction: i8,
        offset: i8,
        price_type: i8,
        limit_price: f64,
        volume: i32,
        // FAK/FOK：CTP 用 `TimeCondition=IOC` 表达，而不是价格类型。
        ioc: i8,
        // FOK：`VolumeCondition=CV` 且 `MinVolume=volume`；FAK 为 AV。
        fok: i8,
    ) -> i32;

    #[allow(clippy::too_many_arguments)]
    pub fn ctp_trade_req_order_action(
        client: *mut CtpTradeClient,
        broker_id: *const c_char,
        investor_id: *const c_char,
        exchange_id: *const c_char,
        instrument_id: *const c_char,
        order_sys_id: *const c_char,
        order_ref: *const c_char,
        front_id: i32,
        session_id: i32,
    ) -> i32;

    /// 查询合约信息（取合约乘数）；两个参数都可传空指针表示不限。
    pub fn ctp_trade_req_qry_instrument(
        client: *mut CtpTradeClient,
        exchange_id: *const c_char,
        instrument_id: *const c_char,
    ) -> i32;

    pub fn ctp_trade_req_qry_account(
        client: *mut CtpTradeClient,
        broker_id: *const c_char,
        investor_id: *const c_char,
        account_id: *const c_char,
    ) -> i32;

    pub fn ctp_trade_req_qry_position(
        client: *mut CtpTradeClient,
        broker_id: *const c_char,
        investor_id: *const c_char,
        instrument_id: *const c_char,
    ) -> i32;

    pub fn ctp_trade_req_qry_orders(
        client: *mut CtpTradeClient,
        broker_id: *const c_char,
        investor_id: *const c_char,
    ) -> i32;

    pub fn ctp_trade_req_qry_trades(
        client: *mut CtpTradeClient,
        broker_id: *const c_char,
        investor_id: *const c_char,
    ) -> i32;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{align_of, size_of};

    /// 与 C 结构的一致性守卫：任何一侧改字段都必须同步改另一侧。
    ///
    /// 数字是按 C 的对齐规则手算的（i32 4 字节对齐、f64 8 字节对齐）：
    /// 资金结构 29 字节字符数组按 8 对齐后占 32，再接 12 个 f64。
    #[test]
    fn trade_struct_layout_is_stable() {
        assert_eq!(size_of::<CtpTradeOrder>(), 240);
        assert_eq!(size_of::<CtpTradeFill>(), 136);
        assert_eq!(size_of::<CtpTradeAccount>(), 128);
        assert_eq!(size_of::<CtpTradePosition>(), 96);
        assert_eq!(size_of::<CtpTradeInstrument>(), 120);
        assert_eq!(align_of::<CtpTradeOrder>(), 8);
    }

    /// 回调表是个函数指针数组，字段少一个都会错位。
    #[test]
    fn callbacks_layout_matches_pointer_table() {
        let ptr = size_of::<*const c_void>();
        assert_eq!(size_of::<CtpTradeCallbacks>(), ptr * 13);
    }
}
