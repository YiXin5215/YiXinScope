//! 多账户边界 DTO：会话状态、交易快照与账户摘要。
//!
//! 这些类型经 `src-tauri/src/export_bindings.rs` 导出为 TS，前端据此区分账户。
//! 字段沿用单账户版本的命名（`snake_case`），只追加账户与状态字段，
//! 保证旧界面在升级后仍能解析。

use serde::Serialize;
use yixin_core::AccountId;
use yixin_scope_engine::LiveSnapshot;
use yixin_scope_gateway_ctp::TdSnapshot;

/// 会话状态机：界面据此区分「连接中」与「断流降级」，而不是只看 `running`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ts_rs::TS)]
#[serde(rename_all = "snake_case")]
pub enum AccountSessionState {
    /// 已创建，等待柜台登录或行情首笔。
    Connecting,
    /// 正常交易中。
    Ready,
    /// 行情断流或对账不一致：仍可平仓，默认禁止开仓。
    Degraded,
    /// 启动失败：会话未建立。
    Failed,
    /// 已停止（用户停止或回放结束）。
    Stopped,
}

impl AccountSessionState {
    pub fn as_str(self) -> &'static str {
        match self {
            AccountSessionState::Connecting => "connecting",
            AccountSessionState::Ready => "ready",
            AccountSessionState::Degraded => "degraded",
            AccountSessionState::Failed => "failed",
            AccountSessionState::Stopped => "stopped",
        }
    }

    /// 是否处于「会话仍活着」的状态（连接中/正常/降级）。
    pub fn is_live(self) -> bool {
        matches!(
            self,
            AccountSessionState::Connecting
                | AccountSessionState::Ready
                | AccountSessionState::Degraded
        )
    }
}

impl Default for AccountSessionState {
    fn default() -> Self {
        AccountSessionState::Stopped
    }
}

/// 交易快照：运行状态 + 引擎快照 + 柜台快照。
#[derive(Debug, Clone, Serialize, ts_rs::TS)]
pub struct TradingSnapshot {
    pub running: bool,
    /// `paper` 或 `ctp`。
    #[ts(type = "\"paper\" | \"ctp\"")]
    pub mode: String,
    pub account_name: Option<String>,
    /// 账户标识（配置 `[[accounts]].name`）；模拟盘或旧调用缺省为空。
    pub account_id: Option<AccountId>,
    pub state: AccountSessionState,
    pub live: Option<LiveSnapshot>,
    pub gateway: Option<TdSnapshot>,
}

impl TradingSnapshot {
    /// 空快照：没有会话时返回它，界面显示「未连接」而不是报错。
    pub fn idle() -> Self {
        TradingSnapshot {
            running: false,
            mode: "paper".into(),
            account_name: None,
            account_id: None,
            state: AccountSessionState::Stopped,
            live: None,
            gateway: None,
        }
    }
}

/// 轻量会话轮询：只含运行状态、账户与柜台快照，供前端每秒兜底刷新。
///
/// 重量级 `live` 快照（净值曲线/成交流水/风控告警）由 `trading-snapshot`
/// 事件按 tick/bar 频率推送，轮询不再每秒全量序列化一遍。
#[derive(Debug, Clone, Serialize, ts_rs::TS)]
pub struct TradingPoll {
    pub running: bool,
    #[ts(type = "\"paper\" | \"ctp\"")]
    pub mode: String,
    pub account_name: Option<String>,
    pub account_id: Option<AccountId>,
    pub state: AccountSessionState,
    pub gateway: Option<TdSnapshot>,
}

impl TradingPoll {
    pub fn idle() -> Self {
        TradingPoll {
            running: false,
            mode: "paper".into(),
            account_name: None,
            account_id: None,
            state: AccountSessionState::Stopped,
            gateway: None,
        }
    }
}

/// 账户会话摘要：会话列表页与多账户总览使用。
#[derive(Debug, Clone, Serialize, ts_rs::TS)]
pub struct SessionSummary {
    pub account_id: Option<AccountId>,
    pub account_name: Option<String>,
    #[ts(type = "\"paper\" | \"ctp\"")]
    pub mode: String,
    pub state: AccountSessionState,
    pub running: bool,
    /// 会话启动时刻（RFC3339，本地时区）。
    pub started_at: String,
    /// 会话订阅的合约数量。
    pub subscribed: usize,
}
