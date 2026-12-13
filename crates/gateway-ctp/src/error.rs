//! 网关错误类型。

/// 网关结果别名。
pub type GatewayResult<T> = std::result::Result<T, GatewayError>;

#[derive(Debug, thiserror::Error)]
pub enum GatewayError {
    /// 编译时未启用 `ctp` feature（或没有 CTP SDK）。
    #[error("CTP 支持未启用：请使用 --features ctp 并配置 CTP SDK 路径")]
    FeatureDisabled,
    #[error("CTP 尚未连接")]
    NotConnected,
    #[error("CTP 尚未登录")]
    NotLoggedIn,
    #[error("配置错误：{0}")]
    Config(String),
    #[error("CTP 请求失败（{code}）：{msg}")]
    Request { code: i32, msg: String },
    #[error("字符串包含 NUL 字符：{0}")]
    NulByte(String),
    #[error("订单号已用尽")]
    OrderRefExhausted,
    #[error("IO 错误：{0}")]
    Io(#[from] std::io::Error),
    #[error("序列化错误：{0}")]
    Json(#[from] serde_json::Error),
    /// 远程交易节点不可用：连接失败、握手拒绝或协议错位。
    #[error("交易节点错误：{0}")]
    Node(String),
}
