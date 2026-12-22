//! 应用基础层：配置、DTO 契约、路径、数据服务与模块注册框架。
//!
//! 这一层不含 Tauri/HTTP 依赖，也不含具体业务模块；策略交易等能力由
//! 各自的 `yixin-scope-mod-*` crate 以 [`modules::Module`] 形式注册进来。

pub mod config;
pub mod dto;
pub mod fetch;
pub mod modules;
pub mod notify;
pub mod services;
pub mod strategy_params;

pub use yixin_app::{error, flow, paths};

pub use config::{
    AccountConfig, AppConfig, GlobalRiskConfig, MultiAccountConfig, NodeConfig, NotifyConfig,
    RiskOverride, live_config, load_calendar,
};
pub use dto::{
    BacktestRequest, BacktestSummary, ClearReport, ContractRow, DataResponse, DatasetDetail,
    DatasetQualitySummary, DatasetReadiness, DeleteReport, ExportReport, GroupChildOrder,
    GroupOrderState, GroupProgress, GroupResult, OptimizeRequest, OptimizeResponse, RejectSource,
    RejectedAccount, ScriptParamSpec, SessionRequest, SinaUpdate, StoreQualityReport, StrategyInfo,
    StrategyInstanceSpec, StrategyRef, StrategyVersion, TickDayInfo,
};
pub use error::{AppError, AppResult};
pub use flow::{flow_tag, front_tag};
pub use modules::{Module, StrategyFactory, StrategyFactoryRegistry};
pub use notify::WebhookNotifier;
pub use paths::{AppPaths, Product};
pub use services::{DataHub, DataService};
