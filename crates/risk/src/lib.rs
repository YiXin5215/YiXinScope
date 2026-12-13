//! 事前风控。
//!
//! 原则：下单前同步校验，任何一条不满足直接拒绝并留痕；平仓单在熔断后
//! 仍然放行（否则无法止损）。

pub mod engine;
pub mod limits;
pub mod monitor;
pub mod reject;
pub mod stats;
pub mod var;

pub use engine::{HaltSource, RiskEngine};
pub use limits::{RiskContext, RiskLimits};
pub use monitor::{
    AlertCode, AlertLevel, GroupBudget, GroupExposure, MonitorInput, MonitorLimits, RiskAlert,
    RiskMonitor,
};
pub use reject::{RiskAuditEntry, RiskReject, RiskRejectCode};
pub use stats::{InstrumentStats, RiskStats};
pub use var::{PortfolioVar, VarLeg, portfolio_var};
