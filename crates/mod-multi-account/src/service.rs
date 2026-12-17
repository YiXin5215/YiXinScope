//! 多账户会话注册表：账户 → 会话的解析、默认账户与批量停止。
//!
//! 默认会话（无账户参数的旧命令）保留「主会话」视图：模拟盘与默认账户走这里。
//! 账户显式指定时按 [`AccountId`] 查找；找不到就报错，绝不静默落到别的账户。

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use yixin_core::AccountId;
use yixin_scope_app::error::{AppError, AppResult};

use crate::dto::SessionSummary;
use crate::dto::{TradingPoll, TradingSnapshot};
use crate::session::{AccountSession, STOP_WAIT};

/// 批量停止结果：失败项只告警，不阻断其他账户收尾。
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, ts_rs::TS)]
pub struct StopReport {
    pub stopped: usize,
    /// 停止超时的账户名。
    pub failed: Vec<String>,
}

#[derive(Default)]
struct Inner {
    /// 无账户会话（模拟盘 / 默认账户）：旧命令的「默认会话视图」。
    primary: Option<Arc<AccountSession>>,
    sessions: BTreeMap<AccountId, Arc<AccountSession>>,
    default_account: Option<AccountId>,
}

/// 多账户会话注册表。
#[derive(Default)]
pub struct MultiAccountService {
    inner: Mutex<Inner>,
}

impl MultiAccountService {
    pub fn new() -> Self {
        MultiAccountService::default()
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Inner>, String> {
        self.inner
            .lock()
            .map_err(|_| "会话注册表状态损坏（锁中毒）".to_string())
    }

    /// 设置默认账户：界面未选择账户时的归属（来自配置或用户切换）。
    pub fn set_default_account(&self, account: Option<AccountId>) {
        if let Ok(mut guard) = self.lock() {
            guard.default_account = account;
        }
    }

    pub fn default_account(&self) -> Option<AccountId> {
        self.lock().ok().and_then(|g| g.default_account.clone())
    }

    /// 登记主会话（模拟盘或默认账户）。已有运行中的主会话时拒绝。
    pub fn install_primary(&self, session: Arc<AccountSession>) -> AppResult<()> {
        let mut guard = self.lock().map_err(|e| AppError::Config(e.to_string()))?;
        if let Some(existing) = guard.primary.as_ref()
            && existing.is_running()
        {
            return Err(AppError::Config(
                "已有运行中的默认交易会话：请先停止再启动".into(),
            ));
        }
        guard.primary = Some(session);
        Ok(())
    }

    /// 登记账户会话。同账户已有运行中的会话时拒绝。
    pub fn install(&self, session: Arc<AccountSession>) -> AppResult<()> {
        let Some(id) = session.account().cloned() else {
            return Err(AppError::Config(
                "账户会话缺少账户标识：模拟盘请用主会话".into(),
            ));
        };
        let mut guard = self.lock().map_err(|e| AppError::Config(e.to_string()))?;
        if let Some(existing) = guard.sessions.get(&id)
            && existing.is_running()
        {
            return Err(AppError::Config(format!(
                "账户 {id} 已有运行中的交易会话：请先停止再启动"
            )));
        }
        guard.sessions.insert(id, session);
        Ok(())
    }

    pub fn primary(&self) -> Option<Arc<AccountSession>> {
        self.lock().ok().and_then(|g| g.primary.clone())
    }

    /// 全部会话（主会话在前）：聚合视图与群组下单读取全账户资金与持仓。
    pub fn all_sessions(&self) -> Vec<Arc<AccountSession>> {
        let Ok(guard) = self.lock() else {
            return Vec::new();
        };
        let mut out = Vec::with_capacity(guard.sessions.len() + 1);
        if let Some(primary) = guard.primary.as_ref() {
            out.push(primary.clone());
        }
        for session in guard.sessions.values() {
            if guard
                .primary
                .as_ref()
                .is_some_and(|p| Arc::ptr_eq(p, session))
            {
                continue;
            }
            out.push(session.clone());
        }
        out
    }

    pub fn get(&self, account: &AccountId) -> Option<Arc<AccountSession>> {
        self.lock()
            .ok()
            .and_then(|g| g.sessions.get(account).cloned())
    }

    /// 查找会话：`None` 走主会话/默认账户；`Some(name)` 精确匹配账户。
    pub fn find(&self, account: Option<&str>) -> Option<Arc<AccountSession>> {
        match account {
            Some(name) => {
                let id = AccountId::new(name).ok()?;
                self.find_id(&id)
            }
            None => {
                let guard = self.lock().ok()?;
                if let Some(primary) = guard.primary.as_ref()
                    && primary.is_running()
                {
                    return Some(primary.clone());
                }
                if let Some(default) = guard.default_account.as_ref()
                    && let Some(session) = guard.sessions.get(default)
                    && session.is_running()
                {
                    return Some(session.clone());
                }
                // 只跑了一个账户时它就是「默认会话」：单账户用户不选账户也能操作。
                let running: Vec<_> = guard
                    .sessions
                    .values()
                    .filter(|s| s.is_running())
                    .cloned()
                    .collect();
                if running.len() == 1 {
                    return Some(running[0].clone());
                }
                guard.primary.clone()
            }
        }
    }

    fn find_id(&self, id: &AccountId) -> Option<Arc<AccountSession>> {
        let guard = self.lock().ok()?;
        if let Some(session) = guard.sessions.get(id) {
            return Some(session.clone());
        }
        // 默认账户的会话可能以主会话形式运行（旧命令启动）。
        guard
            .primary
            .as_ref()
            .filter(|s| s.account() == Some(id))
            .cloned()
    }

    /// 严格解析：找不到会话时报错，供下单/撤单等必须落到具体账户的命令使用。
    pub fn resolve(&self, account: Option<&str>) -> Result<Arc<AccountSession>, String> {
        if let Some(name) = account
            && let Err(e) = AccountId::new(name)
        {
            return Err(format!("账户名非法：{e}"));
        }
        self.find(account).ok_or_else(|| match account {
            Some(name) => format!("账户 {name} 没有运行中的交易会话"),
            None => "当前没有运行中的交易会话".to_string(),
        })
    }

    pub fn list(&self) -> Vec<SessionSummary> {
        let guard = match self.lock() {
            Ok(g) => g,
            Err(_) => return Vec::new(),
        };
        let mut out = Vec::with_capacity(guard.sessions.len() + 1);
        if let Some(primary) = guard.primary.as_ref() {
            out.push(primary.summary());
        }
        for session in guard.sessions.values() {
            // 默认账户的会话可能与主会话是同一个实例：列表里只出现一次。
            if guard
                .primary
                .as_ref()
                .is_some_and(|p| Arc::ptr_eq(p, session))
            {
                continue;
            }
            out.push(session.summary());
        }
        out
    }

    pub fn snapshot(&self, account: Option<&str>) -> TradingSnapshot {
        self.find(account)
            .map(|s| s.snapshot())
            .unwrap_or_else(TradingSnapshot::idle)
    }

    pub fn poll(&self, account: Option<&str>) -> TradingPoll {
        self.find(account)
            .map(|s| s.poll())
            .unwrap_or_else(TradingPoll::idle)
    }

    /// 停止会话：成功停止后从注册表移除，允许同账户重启。
    pub fn stop(&self, account: Option<&str>, timeout: Duration) -> Result<bool, String> {
        let session = self.resolve(account)?;
        // 先拿会话再放锁：停止要等线程收尾，不能持注册表锁阻塞其他命令。
        let stopped = session.stop(timeout);
        if stopped {
            self.forget(&session);
        }
        Ok(stopped)
    }

    fn forget(&self, session: &Arc<AccountSession>) {
        let Ok(mut guard) = self.lock() else {
            return;
        };
        if guard
            .primary
            .as_ref()
            .is_some_and(|p| Arc::ptr_eq(p, session))
        {
            guard.primary = None;
        }
        if let Some(id) = session.account()
            && guard
                .sessions
                .get(id)
                .is_some_and(|s| Arc::ptr_eq(s, session))
        {
            guard.sessions.remove(id);
        }
    }

    /// 丢弃某账户的会话记录（启动失败回滚用）：只在会话已确认未运行时调用。
    pub fn remove(&self, account: &AccountId) {
        let Ok(mut guard) = self.lock() else {
            return;
        };
        if guard.sessions.get(account).is_some_and(|s| !s.is_running()) {
            guard.sessions.remove(account);
        }
    }

    /// 停止全部会话：单个账户超时不影响其他账户收尾。
    pub fn stop_all(&self, timeout: Duration) -> StopReport {
        let sessions: Vec<Arc<AccountSession>> = {
            let Ok(guard) = self.lock() else {
                return StopReport::default();
            };
            let mut all: Vec<_> = guard.sessions.values().cloned().collect();
            if let Some(primary) = guard.primary.as_ref() {
                all.push(primary.clone());
            }
            all
        };
        let mut report = StopReport::default();
        for session in sessions {
            if session.stop(timeout) {
                report.stopped += 1;
            } else {
                report
                    .failed
                    .push(session.account_name().unwrap_or("默认会话").to_string());
            }
            self.forget(&session);
        }
        report
    }
}

/// 供命令层复用的默认等待上限。
pub const DEFAULT_STOP_WAIT: Duration = STOP_WAIT;
