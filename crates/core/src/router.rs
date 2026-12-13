//! 下单路由接口：引擎不依赖具体柜台实现，CTP / 模拟 / 回测都可实现。

use thiserror::Error;

use crate::order::{OrderId, OrderRequest};

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum RouterError {
    #[error("网关未连接")]
    NotConnected,
    #[error("风控拒绝: {0}")]
    RiskRejected(String),
    #[error("柜台拒绝: {0}")]
    Rejected(String),
    #[error("发送失败: {0}")]
    SendFailed(String),
    #[error("内部错误: {0}")]
    Internal(String),
}

pub trait OrderRouter: Send + Sync {
    /// 下单，返回本地订单号（同步返回表示「已交给网关」，不代表成交）。
    fn place_order(&self, req: OrderRequest) -> Result<OrderId, RouterError>;

    /// 撤单。
    fn cancel_order(&self, id: OrderId) -> Result<(), RouterError>;
}
