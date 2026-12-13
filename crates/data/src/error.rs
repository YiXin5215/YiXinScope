use thiserror::Error;

pub type Result<T, E = DataError> = std::result::Result<T, E>;

#[derive(Debug, Error)]
pub enum DataError {
    #[error("IO 错误: {0}")]
    Io(#[from] std::io::Error),

    #[error("Parquet 错误: {0}")]
    Parquet(#[from] parquet::errors::ParquetError),

    #[error("Arrow 错误: {0}")]
    Arrow(#[from] arrow::error::ArrowError),

    #[error("TOML 解析失败 {path}: {source}")]
    Toml {
        path: String,
        #[source]
        source: toml::de::Error,
    },

    #[error("Parquet 表结构不符合预期: {0}")]
    Schema(String),

    #[error("数据目录不存在: {0}")]
    MissingDir(String),

    #[error("合约规格缺失: {0}")]
    MissingSpec(String),

    #[error("数据为空: {0}")]
    Empty(String),
}
