use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RiskRejectCode {
    OrderTooLarge,
    PositionLimit,
    DailyLossLimit,
    OrderRateLimit,
    CancelRateLimit,
    /// 单日「报单 + 撤单」合计笔数超过上限。
    DailyRequestLimit,
    PriceDeviation,
    OutOfSession,
    InsufficientFunds,
    InvalidOrder,
    Halted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RiskReject {
    pub code: RiskRejectCode,
    pub message: String,
}

impl RiskReject {
    pub fn new(code: RiskRejectCode, message: impl Into<String>) -> Self {
        RiskReject {
            code,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for RiskReject {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[{:?}] {}", self.code, self.message)
    }
}

impl std::error::Error for RiskReject {}

/// 风控留痕：每笔拒绝/放行都可追溯。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RiskAuditEntry {
    pub ts: chrono::NaiveDateTime,
    pub instrument: String,
    pub summary: String,
    pub accepted: bool,
    pub reason: Option<String>,
}
