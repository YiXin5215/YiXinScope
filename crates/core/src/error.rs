//! 统一错误类型。

use thiserror::Error;

pub type Result<T, E = CoreError> = std::result::Result<T, E>;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum CoreError {
    #[error("无法解析合约代码: {0}（期望形如 rb2601 或 MA605）")]
    InvalidInstrument(String),

    #[error("无法解析交易时段: {0}（期望形如 21:00-23:00）")]
    InvalidSession(String),

    #[error("价格为负或溢出: {0}")]
    InvalidPrice(String),

    #[error("数值越界: {0}")]
    Overflow(String),

    #[error("参数非法: {0}")]
    InvalidArgument(String),

    #[error("缺少合约规格: {0}")]
    MissingSpec(String),

    #[error("资金不足: 需要 {need}，可用 {available}")]
    InsufficientFunds { need: String, available: String },
}
