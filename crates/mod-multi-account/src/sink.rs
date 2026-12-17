//! 会话事件外发：把后台线程的快照/错误/状态回调接到壳层事件总线。
//!
//! 本 crate 不依赖 Tauri：壳层实现 [`SessionSink`] 后通过 [`SinkCell`] 注入，
//! 注入前的事件直接丢弃（只在启动早期可能出现，不阻塞线程）。

use std::sync::{Arc, RwLock};

use yixin_core::AccountId;
use yixin_scope_engine::LiveSnapshot;

use crate::dto::AccountSessionState;

/// 会话事件接收端（由壳层实现）。
pub trait SessionSink: Send + Sync {
    /// 一笔 tick/bar 处理完成后的快照。`account` 为空表示默认会话（兼容旧事件）。
    fn snapshot(&self, account: Option<&AccountId>, snapshot: &LiveSnapshot);
    /// 会话内错误（事件处理失败、行情断流、对账失败等）。
    fn error(&self, account: Option<&AccountId>, message: &str);
    /// 会话已停止（后台线程退出、槽位已清空）。
    fn stopped(&self, account: Option<&AccountId>);
    /// 会话状态迁移。
    fn state(&self, account: Option<&AccountId>, state: AccountSessionState);
}

/// 事件接收端的可替换单元：壳层在 Tauri `setup` 阶段注入实现。
#[derive(Default)]
pub struct SinkCell {
    sink: RwLock<Option<Arc<dyn SessionSink>>>,
}

impl SinkCell {
    pub fn new() -> Arc<Self> {
        Arc::new(SinkCell::default())
    }

    /// 注入事件接收端；重复调用会替换旧实现（测试与热重载场景）。
    pub fn set(&self, sink: Arc<dyn SessionSink>) {
        if let Ok(mut guard) = self.sink.write() {
            *guard = Some(sink);
        }
    }

    pub fn is_set(&self) -> bool {
        self.sink.read().map(|g| g.is_some()).unwrap_or(false)
    }

    pub fn snapshot(&self, account: Option<&AccountId>, snapshot: &LiveSnapshot) {
        if let Some(sink) = self.get() {
            sink.snapshot(account, snapshot);
        }
    }

    pub fn error(&self, account: Option<&AccountId>, message: &str) {
        if let Some(sink) = self.get() {
            sink.error(account, message);
        }
    }

    pub fn stopped(&self, account: Option<&AccountId>) {
        if let Some(sink) = self.get() {
            sink.stopped(account);
        }
    }

    pub fn state(&self, account: Option<&AccountId>, state: AccountSessionState) {
        if let Some(sink) = self.get() {
            sink.state(account, state);
        }
    }

    fn get(&self) -> Option<Arc<dyn SessionSink>> {
        self.sink.read().ok().and_then(|g| g.clone())
    }
}
