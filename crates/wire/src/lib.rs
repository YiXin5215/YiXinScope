//! 主控与交易节点之间的传输层。
//!
//! 一条连接对应一个通道：控制请求、事件回报、行情控制、行情推送各自独占连接，
//! 避免慢的行情推送把下单请求堵在同一个 socket 后面。
//!
//! 帧格式是「4 字节大端长度 + UTF-8 JSON」，只为可读性与排障方便；
//! 控制流量每秒几十条、行情每秒几百条，这个开销可以接受。

pub mod frame;
pub mod protocol;

pub use frame::{FrameError, MAX_FRAME_BYTES, read_frame, write_frame};
pub use protocol::{
    AccountInfo, CLOCK_SKEW_NOTICE_MS, Hello, Key, MAX_CLOCK_SKEW_MS, MdOpen, PROTOCOL_VERSION,
    Push, Request, Response, Role, Welcome,
};

/// 当前时间（Unix 毫秒）。
///
/// 握手两侧都用它填 `ts_ms`：只用来粗测时钟偏差，不参与任何业务时间戳，
/// 所以系统时间回拨导致的异常值由调用方按「不超过阈值」处理。
pub fn now_ms() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_millis() as i64,
        // 系统时间早于 1970（未校时的工控机常见）：给 0，表示「未提供」。
        Err(_) => 0,
    }
}
