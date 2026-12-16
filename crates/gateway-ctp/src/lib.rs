//! CTP 网关：行情（MdApi）+ 交易（TraderApi）。
//!
//! 设计要点：
//! - **默认不编译 C++**：`ctp` feature 关闭时，[`MdGateway::start`] /
//!   [`TdGateway::start`] 返回 [`GatewayError::FeatureDisabled`]，整个工作区仍可构建；
//! - 回调线程只做「转换 + 投递事件」，绝不阻塞、不做 IO；
//! - 所有回报通过 crossbeam channel 交给引擎线程，网关本身不持有策略状态。

// 关闭 `ctp` feature 时，回调侧的转换函数确实无人调用，属预期情况。
#![cfg_attr(not(feature = "ctp"), allow(dead_code, unused_imports))]

mod api;
mod error;
#[cfg(feature = "ctp")]
mod ffi_md;
#[cfg(feature = "ctp")]
mod ffi_td;
mod flow;
pub mod health;
pub mod md;
pub mod td;

pub use api::{TdGatewayApi, gateway_router};
pub use error::{GatewayError, GatewayResult};
pub use health::{ConnEvent, GatewayHealth, GatewaySessionState};
pub use md::{CtpMdConfig, MdGateway};
pub use td::{CtpTdConfig, TdGateway, TdInstrument, TdSnapshot};

/// 回调守卫：panic 穿过 `extern "C"` 边界会直接 abort 整个进程，
/// 因此每个 CTP 回调体都包在这里，出错只记日志、不让进程退出。
#[cfg(feature = "ctp")]
pub(crate) fn guard_callback(name: &'static str, f: impl FnOnce()) {
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).is_err() {
        tracing::error!(callback = name, "CTP 回调发生 panic，已拦截");
    }
}
