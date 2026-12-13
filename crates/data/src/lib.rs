//! 数据层。
//!
//! 与第三方数据源彻底解耦：外部 Python 脚本导出 Parquet，本 crate 只负责读、
//! 校验、拼接、落库。目录约定见 [`BarStore`]。

pub mod bar_builder;
pub mod cache;
pub mod catalog;
pub mod continuous;
pub mod error;
pub mod mock;
pub mod products;
pub mod quality;
pub mod recorder;
pub mod resample;
pub mod specs;
pub mod store;

pub use bar_builder::{BarBuilder, BarSet};
pub use catalog::DataCatalog;
pub use continuous::{AdjustMode, ContinuousResult, ContractSeries, RollEvent, stitch_continuous};
pub use error::{DataError, Result};
pub use mock::{MockConfig, MockMd};
pub use products::{ProductInfo, ProductInfos};
pub use quality::{QualityIssue, QualityReport, Severity, validate_bars};
pub use recorder::{TickDayStat, TickRecorder};
pub use resample::{
    PERSISTED_PERIODS, aggregate_bars, aggregate_daily_bars, is_persisted_period, period_minutes,
};
pub use specs::{ContractRow, InstrumentSpecs};
pub use store::{BarStore, Coverage, DayIndex, DeleteStat, Gap};
