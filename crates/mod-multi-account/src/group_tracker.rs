//! 父单跟踪：按标签保存群组单，轮询各账户快照折算父单进度，支持整组撤单。
//!
//! 父单只存在于编排层与审计日志，子单仍由各账户会话持有；这里按
//! `(group_tag, account)` 记录委托号，进度以会话快照里的委托状态为准。

use std::collections::BTreeMap;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use yixin_core::{OrderId, OrderStatus};
use yixin_scope_app::{GroupChildOrder, GroupOrderState, GroupProgress};

use crate::service::MultiAccountService;

/// 整组撤单结果：单个子单失败只记录，不阻断其他账户。
#[derive(Debug, Clone, Serialize, Deserialize, ts_rs::TS)]
pub struct GroupCancelReport {
    pub group_tag: String,
    pub canceled: usize,
    pub failed: Vec<String>,
    pub state: GroupOrderState,
}

#[derive(Default)]
struct Stored {
    /// `None` 表示标签已占用但仍在提交中：防止并发重复提交同一父单。
    progress: Option<GroupProgress>,
}

/// 父单跟踪器：内存索引 + 幂等标签。
#[derive(Default)]
pub struct GroupTracker {
    inner: Mutex<BTreeMap<String, Stored>>,
}

impl GroupTracker {
    pub fn new() -> Self {
        GroupTracker::default()
    }

    /// 预占标签：同一标签只允许一个父单，提交失败须调用 [`Self::release`] 释放。
    pub fn reserve(&self, tag: &str) -> Result<(), String> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| "群组单索引损坏（锁中毒）".to_string())?;
        match guard.get(tag) {
            Some(Stored { progress: Some(_) }) => Err(format!("群组标签 {tag} 已存在")),
            Some(Stored { progress: None }) => Err(format!("群组标签 {tag} 正在提交")),
            None => {
                guard.insert(tag.to_string(), Stored { progress: None });
                Ok(())
            }
        }
    }

    /// 释放标签（分配失败等未产生父单的场景）。
    pub fn release(&self, tag: &str) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.remove(tag);
        }
    }

    /// 登记父单：覆盖预占位。重复登记直接覆盖（重试同标签前须先 release）。
    pub fn record(&self, progress: GroupProgress) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.insert(
                progress.group_tag.clone(),
                Stored {
                    progress: Some(progress),
                },
            );
        }
    }

    /// 单个父单进度：读各账户会话快照折算成交与终态。
    pub fn progress(&self, hub: &MultiAccountService, tag: &str) -> Option<GroupProgress> {
        let stored = self.stored(tag)?;
        Some(build_progress(hub, &stored))
    }

    /// 全部父单进度（按标签字典序）。
    pub fn list(&self, hub: &MultiAccountService) -> Vec<GroupProgress> {
        let stored: Vec<GroupProgress> = {
            let Ok(guard) = self.inner.lock() else {
                return Vec::new();
            };
            guard.values().filter_map(|s| s.progress.clone()).collect()
        };
        stored.iter().map(|p| build_progress(hub, p)).collect()
    }

    /// 整组撤单：撤销所有仍在活动的子单，返回撤单数量与失败明细。
    pub fn cancel(
        &self,
        hub: &MultiAccountService,
        tag: &str,
    ) -> Result<GroupCancelReport, String> {
        let stored = self
            .stored(tag)
            .ok_or_else(|| format!("群组单 {tag} 不存在"))?;
        let mut canceled = 0usize;
        let mut failed = Vec::new();
        for child in &stored.children {
            let Some(id) = child.order_id else {
                continue;
            };
            let Some(session) = hub.find(Some(child.account.as_str())) else {
                failed.push(format!("{}: 会话已停止", child.account.as_str()));
                continue;
            };
            let status = order_status(&session, id);
            match status {
                Some(s) if s.is_terminal() => {}
                None => failed.push(format!(
                    "{}: 委托 {id} 不在快照中，状态未知",
                    child.account.as_str()
                )),
                Some(_) => match session.service(|svc| svc.cancel(id).map_err(|e| e.to_string())) {
                    Ok(()) => canceled += 1,
                    Err(e) => failed.push(format!("{}: {e}", child.account.as_str())),
                },
            }
        }
        let state = build_progress(hub, &stored).state;
        Ok(GroupCancelReport {
            group_tag: tag.to_string(),
            canceled,
            failed,
            state,
        })
    }

    fn stored(&self, tag: &str) -> Option<GroupProgress> {
        self.inner
            .lock()
            .ok()?
            .get(tag)
            .and_then(|s| s.progress.clone())
    }
}

fn build_progress(hub: &MultiAccountService, base: &GroupProgress) -> GroupProgress {
    let mut filled_qty = 0i64;
    let children: Vec<GroupChildOrder> = base
        .children
        .iter()
        .map(|child| {
            let mut next = child.clone();
            if let Some(id) = child.order_id {
                match hub.find(Some(child.account.as_str())) {
                    Some(session) => match order_status(&session, id) {
                        Some(status) => {
                            next.state = state_of(status);
                            if let Some(order) = order_of(&session, id) {
                                next.filled_qty = order.filled_qty;
                                if status == OrderStatus::Rejected {
                                    next.reason = order.message.clone();
                                }
                            }
                        }
                        None => {
                            next.reason = Some("委托不在会话快照中，状态未知".into());
                        }
                    },
                    None => next.reason = Some("会话已停止，状态未知".into()),
                }
            }
            filled_qty += next.filled_qty;
            next
        })
        .collect();
    let state = aggregate_state(&children);
    GroupProgress {
        group_tag: base.group_tag.clone(),
        state,
        total_qty: base.total_qty,
        filled_qty,
        children,
        rejected: base.rejected.clone(),
    }
}

fn order_status(
    session: &std::sync::Arc<crate::AccountSession>,
    id: OrderId,
) -> Option<OrderStatus> {
    order_of(session, id).map(|o| o.status)
}

fn order_of(
    session: &std::sync::Arc<crate::AccountSession>,
    id: OrderId,
) -> Option<yixin_core::Order> {
    session
        .snapshot()
        .live
        .and_then(|live| live.orders.into_iter().find(|o| o.id == id))
}

/// 单笔委托状态 → 父单状态机的子单状态。
fn state_of(status: OrderStatus) -> GroupOrderState {
    match status {
        OrderStatus::Pending => GroupOrderState::Pending,
        OrderStatus::Submitted | OrderStatus::Accepted | OrderStatus::PartiallyFilled => {
            GroupOrderState::Working
        }
        OrderStatus::Filled => GroupOrderState::Filled,
        OrderStatus::Canceled => GroupOrderState::Cancelled,
        OrderStatus::Rejected => GroupOrderState::Rejected,
        OrderStatus::Unknown => GroupOrderState::Pending,
    }
}

fn aggregate_state(children: &[GroupChildOrder]) -> GroupOrderState {
    let live: Vec<&GroupChildOrder> = children.iter().filter(|c| c.order_id.is_some()).collect();
    if live.is_empty() {
        return GroupOrderState::Rejected;
    }
    let had_reject = children
        .iter()
        .any(|c| c.state == GroupOrderState::Rejected);
    let mut filled = 0usize;
    let mut cancelled = 0usize;
    let mut rejected = 0usize;
    for child in &live {
        match child.state {
            GroupOrderState::Filled => filled += 1,
            GroupOrderState::Cancelled => cancelled += 1,
            GroupOrderState::Rejected => rejected += 1,
            _ => return GroupOrderState::Working,
        }
    }
    if filled == live.len() {
        return if had_reject {
            GroupOrderState::Mixed
        } else {
            GroupOrderState::Filled
        };
    }
    if cancelled == live.len() {
        return if had_reject {
            GroupOrderState::Mixed
        } else {
            GroupOrderState::Cancelled
        };
    }
    if rejected == live.len() && !had_reject {
        return GroupOrderState::Rejected;
    }
    GroupOrderState::Mixed
}
