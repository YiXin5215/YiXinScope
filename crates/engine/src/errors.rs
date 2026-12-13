use thiserror::Error;

pub type Result<T, E = EngineError> = std::result::Result<T, E>;

#[derive(Debug, Error)]
pub enum EngineError {
    #[error("策略错误: {0}")]
    Strategy(#[from] yixin_strategy::StrategyError),

    #[error("合约规格缺失: {0}")]
    MissingSpec(String),

    #[error("持仓不足: 需要平 {need} 手，实际 {have} 手")]
    InsufficientPosition { need: i64, have: i64 },

    #[error("资金不足: 需要 {need}，可用 {available}")]
    InsufficientFunds { need: String, available: String },

    #[error("数据为空或时间乱序: {0}")]
    BadData(String),

    /// 调用方主动取消（进度回调返回 false），不视为错误数据。
    #[error("任务已取消")]
    Cancelled,

    #[error("风控拒绝: {0}")]
    RiskRejected(String),

    #[error("网关错误: {0}")]
    Router(String),

    #[error("内部错误: {0}")]
    Internal(String),
}
