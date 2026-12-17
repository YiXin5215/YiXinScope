//! 远程交易节点：把网关调用翻译成跨机请求。
//!
//! - [`RemoteGateway`] 实现 [`TdGatewayApi`](yixin_scope_gateway_ctp::TdGatewayApi)，
//!   对上层完全等价于本地 CTP 网关，`TradingService` 不必区分；
//! - [`node_md_factory`] 让共享行情枢纽按账户归属挑本地或远端连接。

mod conn;
mod gateway;
mod md;

pub use gateway::{NodeEndpoint, NodeRegistry, RemoteGateway};
pub use md::node_md_factory;
