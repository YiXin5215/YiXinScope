//! 多账户编排层：会话注册表、生命周期隔离与共享行情枢纽。
//!
//! 本模块是组合根（ADR-001）：允许单向依赖 [`yixin_scope_mod_strategy_trading`]，
//! 反向禁止；跨层数据只走 `yixin_scope_app::dto` 与 [`dto`] 中的契约类型。
//!
//! - [`AccountSession`]：一个账户一个会话，持有独立的会话槽位与停止标志；
//! - [`MultiAccountService`]：会话注册表，负责默认账户解析与批量停止；
//! - [`SharedMdHub`]：同前置的账户共用一条行情连接，tick 扇出到各会话；
//! - [`SinkCell`]：把快照/错误/状态回调接到壳层事件总线（本 crate 不依赖 Tauri）。

pub mod aggregate;
pub mod dto;
pub mod fanout;
pub mod global_risk;
pub mod group_journal;
pub mod group_tracker;
pub mod md_hub;
pub mod remote;
pub mod service;
pub mod session;
pub mod sink;

pub use aggregate::{AccountAggregate, AggregateSnapshot, aggregate};
pub use dto::{AccountSessionState, SessionSummary, TradingPoll, TradingSnapshot};
pub use fanout::{AllocationInput, GroupFanOut, allocate};
pub use global_risk::{
    GlobalExposure, GlobalFlattenReport, GlobalRiskGuard, GlobalRiskLimits, GlobalRiskStatus,
    GlobalRiskTrip, GroupBudgetUsage, exposure, flatten_all,
};
pub use group_journal::GroupJournal;
pub use group_tracker::{GroupCancelReport, GroupTracker};
pub use md_hub::{
    MdAttachConfig, MdFactory, MdGroupInfo, MdLink, MdSubscription, SharedMdHub, default_md_factory,
};
pub use remote::{NodeEndpoint, NodeRegistry, RemoteGateway, node_md_factory};
pub use service::{DEFAULT_STOP_WAIT, MultiAccountService, StopReport};
pub use session::{AccountSession, CtpSessionOptions, StalePolicy};
pub use sink::{SessionSink, SinkCell};
