//! CTP bridge 的 Rust FFI 声明。
//!
//! [`CtpMdTick`] 必须与 `bridge/ctp_md_bridge.h` 中的 C 结构保持
//! **字段顺序、类型、数组长度完全一致**，否则会读到错位的内存。

#![allow(non_camel_case_types)]

use std::os::raw::{c_char, c_void};

pub const CTP_MD_DEPTH: usize = 5;

/// 与 C 侧 `CtpMdTick` 一一对应。
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CtpMdTick {
    pub trading_day: [c_char; 9],
    pub action_day: [c_char; 9],
    pub instrument_id: [c_char; 32],
    pub exchange_id: [c_char; 16],
    pub update_time: [c_char; 16],

    pub update_millisec: i32,
    pub volume: i64,

    pub last_price: f64,
    pub open_price: f64,
    pub highest_price: f64,
    pub lowest_price: f64,
    pub pre_close_price: f64,
    pub pre_settlement_price: f64,
    pub pre_open_interest: f64,
    pub close_price: f64,
    pub settlement_price: f64,
    pub upper_limit_price: f64,
    pub lower_limit_price: f64,
    pub average_price: f64,
    pub turnover: f64,
    pub open_interest: f64,

    pub banding_upper_price: f64,
    pub banding_lower_price: f64,

    pub bid_price: [f64; CTP_MD_DEPTH],
    pub bid_volume: [i64; CTP_MD_DEPTH],
    pub ask_price: [f64; CTP_MD_DEPTH],
    pub ask_volume: [i64; CTP_MD_DEPTH],
}

/// 不透明句柄，永远通过指针使用。
#[repr(C)]
pub struct CtpMdClient {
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
    CbConnected: fn(*mut CtpMdClient, *mut c_void),
    CbDisconnected: fn(*mut CtpMdClient, *mut c_void, i32),
    CbHeartBeatWarning: fn(*mut CtpMdClient, *mut c_void, i32),
    CbLogin: fn(*mut CtpMdClient, *mut c_void, i32, *const c_char, *const c_char, i32, i32),
    CbTick: fn(*mut CtpMdClient, *mut c_void, *const CtpMdTick),
    CbSubResult: fn(*mut CtpMdClient, *mut c_void, *const c_char, i32, *const c_char, i32, i32),
    CbError: fn(*mut CtpMdClient, *mut c_void, i32, *const c_char),
}

#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub struct CtpMdCallbacks {
    pub on_connected: CbConnected,
    pub on_disconnected: CbDisconnected,
    pub on_heartbeat_warning: CbHeartBeatWarning,
    pub on_login: CbLogin,
    pub on_tick: CbTick,
    pub on_sub_result: CbSubResult,
    pub on_error: CbError,
}

unsafe extern "C" {
    pub fn ctp_md_create(
        flow_path: *const c_char,
        use_udp: i32,
        multicast: i32,
        production_mode: i32,
    ) -> *mut CtpMdClient;

    pub fn ctp_md_set_callbacks(
        client: *mut CtpMdClient,
        ud: *mut c_void,
        cbs: *const CtpMdCallbacks,
    );

    pub fn ctp_md_register_front(client: *mut CtpMdClient, front_addr: *const c_char);

    pub fn ctp_md_init(client: *mut CtpMdClient);

    // 刻意不声明 `ctp_md_join`：它只能在 `Release` 之前调用，`Release` 之后
    // 再 `Join` 会在 CTP 网络层崩溃（详见 ctp_md_bridge.cpp 的注释）。
    // 关闭路径只走 `ctp_md_release`，从 API 层面杜绝误用。
    pub fn ctp_md_release(client: *mut CtpMdClient);

    pub fn ctp_md_req_login(
        client: *mut CtpMdClient,
        broker_id: *const c_char,
        user_id: *const c_char,
        password: *const c_char,
    ) -> i32;

    pub fn ctp_md_subscribe(
        client: *mut CtpMdClient,
        instrument_ids: *mut *mut c_char,
        count: i32,
    ) -> i32;

    pub fn ctp_md_unsubscribe(
        client: *mut CtpMdClient,
        instrument_ids: *mut *mut c_char,
        count: i32,
    ) -> i32;
}

/// 把定长 `char[N]` 数组转成 `String`（遇 NUL 截断，非法 UTF-8 用替换字符兜底）。
///
/// # Safety
/// `arr` 必须指向合法可读内存。
pub unsafe fn fixed_cstr(arr: &[c_char]) -> String {
    let bytes = std::slice::from_raw_parts(arr.as_ptr() as *const u8, arr.len());
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

/// 读取 C 字符串指针，空指针返回空串。
///
/// # Safety
/// `p` 必须是合法 C 字符串或空指针。
pub unsafe fn ptr_cstr(p: *const c_char) -> String {
    if p.is_null() {
        return String::new();
    }
    std::ffi::CStr::from_ptr(p).to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{align_of, size_of};

    /// 与 C 结构的一致性守卫：任何一侧改字段都必须同步修改另一侧。
    #[test]
    fn tick_layout_is_stable() {
        assert_eq!(size_of::<CtpMdTick>(), 384);
        assert_eq!(align_of::<CtpMdTick>(), 8);
    }
}
