//! 应用错误。

pub type AppResult<T> = std::result::Result<T, AppError>;

#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("配置错误：{0}")]
    Config(String),
    #[error("参数错误：{0}")]
    Invalid(String),
    #[error("数据错误：{0}")]
    Data(#[from] yixin_data::DataError),
    #[error("策略错误：{0}")]
    Strategy(#[from] yixin_strategy::StrategyError),
    #[error("引擎错误：{0}")]
    Engine(#[from] yixin_scope_engine::EngineError),
    #[error("引擎异常：{0}")]
    EnginePanic(String),
    #[error("IO 错误：{0}")]
    Io(#[from] std::io::Error),
    #[error("TOML 解析失败：{0}")]
    Toml(#[from] toml::de::Error),
    #[error("JSON 错误：{0}")]
    Json(#[from] serde_json::Error),
    #[error("解析失败：{0}")]
    Parse(String),
    #[error("外部工具错误：{0}")]
    External(String),
}
