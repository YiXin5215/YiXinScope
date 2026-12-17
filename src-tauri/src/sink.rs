//! 会话事件出口：后台交易线程 → Tauri 事件总线。
//!
//! 事件分两套：
//! - 旧事件 `trading-snapshot` / `trading-error` / `trading-stopped`：只在默认会话
//!   （无账户）时发送，保持既有前端可用；
//! - 新事件 `session-*`：总是携带账户标识，前端多账户视图统一消费这一套，
//!   事件名不再按账户拼接（Tauri 允许，但前端要为每个账户订阅一次，容易漏）。

use tauri::{AppHandle, Emitter};
use yixin_core::AccountId;
use yixin_scope_engine::LiveSnapshot;
use yixin_scope_mod_multi_account::{AccountSessionState, SessionSink};

/// 单个账户的快照事件。
#[derive(Debug, Clone, serde::Serialize, ts_rs::TS)]
pub(crate) struct SessionSnapshotEvent {
    /// 账户标识；默认会话（模拟盘/单账户）为空。
    pub account: Option<AccountId>,
    pub snapshot: LiveSnapshot,
}

/// 会话错误事件。
#[derive(Debug, Clone, serde::Serialize, ts_rs::TS)]
pub(crate) struct SessionErrorEvent {
    pub account: Option<AccountId>,
    pub message: String,
}

/// 会话状态迁移事件。
#[derive(Debug, Clone, serde::Serialize, ts_rs::TS)]
pub(crate) struct SessionStateEvent {
    pub account: Option<AccountId>,
    pub state: AccountSessionState,
}

/// 会话结束事件。
#[derive(Debug, Clone, serde::Serialize, ts_rs::TS)]
pub(crate) struct SessionStoppedEvent {
    pub account: Option<AccountId>,
}

/// 把会话回调转成前端事件的出口。
pub(crate) struct EventSink {
    app: AppHandle,
}

impl EventSink {
    pub(crate) fn new(app: AppHandle) -> Self {
        EventSink { app }
    }
}

impl SessionSink for EventSink {
    fn snapshot(&self, account: Option<&AccountId>, snapshot: &LiveSnapshot) {
        let _ = self.app.emit(
            "session-snapshot",
            SessionSnapshotEvent {
                account: account.cloned(),
                snapshot: snapshot.clone(),
            },
        );
        if account.is_none() {
            let _ = self.app.emit("trading-snapshot", snapshot);
        }
    }

    fn error(&self, account: Option<&AccountId>, message: &str) {
        let _ = self.app.emit(
            "session-error",
            SessionErrorEvent {
                account: account.cloned(),
                message: message.to_string(),
            },
        );
        if account.is_none() {
            let _ = self.app.emit("trading-error", message.to_string());
        }
    }

    fn stopped(&self, account: Option<&AccountId>) {
        let _ = self.app.emit(
            "session-stopped",
            SessionStoppedEvent {
                account: account.cloned(),
            },
        );
        if account.is_none() {
            let _ = self.app.emit("trading-stopped", ());
        }
    }

    fn state(&self, account: Option<&AccountId>, state: AccountSessionState) {
        let _ = self.app.emit(
            "session-state",
            SessionStateEvent {
                account: account.cloned(),
                state,
            },
        );
    }
}
