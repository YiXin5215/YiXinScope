//! 群组下单：分配手数 → 逐户预检 → 逐户下单 → 父单记录。
//!
//! 分配是纯函数（`allocate`），便于单元测试穷举取整与边界；`GroupFanOut`
//! 只负责把分配结果落到各账户会话，并把「账户不可用 / 本地风控软拒单 /
//! 柜台报错」折算成父单上的拒绝原因，绝不让单个账户失败拖垮整批。
//!
//! 对外的父子单契约复用 `yixin_scope_app::dto`（`GroupProgress` / `GroupChildOrder` /
//! `RejectedAccount`）：编排层不另造一套 UI 形状，事件与轮询共用同一份 wire 类型。

use std::collections::HashMap;
use std::sync::Arc;

use yixin_scope_app::{
    GroupChildOrder, GroupOrderState, GroupProgress, RejectSource, RejectedAccount,
};
use yixin_core::group::{AccountQty, AllocationPolicy, GroupOrderRequest};
use yixin_core::{
    AccountId, Direction, InstrumentId, Money, Offset, OrderId, OrderRequest, OrderType,
};

use crate::AccountSessionState;
use crate::global_risk::{GlobalRiskGuard, exposure};
use crate::group_journal::GroupJournal;
use crate::group_tracker::GroupTracker;
use crate::service::MultiAccountService;
use crate::session::AccountSession;

/// 分配输入：账户可用资金与当前净持仓（多头为正、空头为负）。
#[derive(Debug, Clone)]
pub struct AllocationInput {
    pub account: AccountId,
    pub available: Money,
    pub net_lots: i64,
}

/// 分配算法：按策略把总手数拆到各账户。
///
/// 取整统一用「最大余额法」：先按比例取整，剩余手数按小数余额从大到小逐户 +1，
/// 保证拆分后的总和恰好等于计划总量（不出现少发一手）。
pub fn allocate(
    req: &GroupOrderRequest,
    inputs: &[AllocationInput],
) -> Result<Vec<AccountQty>, String> {
    if inputs.is_empty() {
        return Err("没有可参与分配的账户".into());
    }
    // 分配输入可以只是请求账户的子集（预检失败的账户已被排除），
    // 但不得出现请求之外或重复的账户。
    let mut seen: Vec<&str> = Vec::with_capacity(inputs.len());
    for input in inputs {
        if !req.accounts.iter().any(|a| a == &input.account) {
            return Err(format!(
                "账户 {} 不在本次群组清单内",
                input.account.as_str()
            ));
        }
        if seen.contains(&input.account.as_str()) {
            return Err(format!("账户 {} 重复出现", input.account.as_str()));
        }
        seen.push(input.account.as_str());
    }
    let accounts: Vec<AccountId> = inputs.iter().map(|i| i.account.clone()).collect();

    let shares = match &req.policy {
        AllocationPolicy::EqualLots => {
            let total = require_total(req)?;
            let weights = vec![1u64; inputs.len()];
            distribute(total, &weights, &accounts)?
        }
        AllocationPolicy::CapitalRatio => {
            let total = require_total(req)?;
            let weights: Vec<u64> = inputs
                .iter()
                .map(|i| i.available.cents().max(0) as u64)
                .collect();
            if weights.iter().all(|w| *w == 0) {
                return Err("参与账户可用资金全为 0，无法按资金比例分配".into());
            }
            distribute(total, &weights, &accounts)?
        }
        AllocationPolicy::FixedWeights { weights } => {
            let total = require_total(req)?;
            let table: HashMap<&str, u32> = weights
                .iter()
                .map(|w| (w.account.as_str(), w.weight))
                .collect();
            let mut list = Vec::with_capacity(inputs.len());
            for input in inputs {
                let weight = table
                    .get(input.account.as_str())
                    .ok_or_else(|| format!("账户 {} 缺少固定权重", input.account.as_str()))?;
                list.push(u64::from(*weight));
            }
            if list.iter().all(|w| *w == 0) {
                return Err("固定权重全为 0，无法分配".into());
            }
            distribute(total, &list, &accounts)?
        }
        AllocationPolicy::PositionDelta => {
            let targets = req
                .target_positions
                .as_ref()
                .ok_or("按净持仓配平需要 target_positions")?;
            let table: HashMap<&str, i64> = targets
                .iter()
                .map(|t| (t.account.as_str(), t.qty))
                .collect();
            let sign = direction_sign(req.direction);
            let mut out = Vec::with_capacity(inputs.len());
            for input in inputs {
                let target = *table
                    .get(input.account.as_str())
                    .ok_or_else(|| format!("账户 {} 缺少目标净持仓", input.account.as_str()))?;
                let delta = target - input.net_lots;
                if delta != 0 && delta.signum() != sign {
                    return Err(format!(
                        "账户 {} 的目标净持仓需要反向下单，请改用反手流程",
                        input.account.as_str()
                    ));
                }
                out.push(AccountQty {
                    account: input.account.clone(),
                    qty: delta.abs(),
                });
            }
            out
        }
        AllocationPolicy::Manual => {
            let table = req
                .per_account
                .as_ref()
                .ok_or("逐账户手动分配需要 per_account")?;
            let map: HashMap<&str, i64> =
                table.iter().map(|t| (t.account.as_str(), t.qty)).collect();
            let mut out = Vec::with_capacity(inputs.len());
            for input in inputs {
                let qty = *map
                    .get(input.account.as_str())
                    .ok_or_else(|| format!("账户 {} 缺少手数", input.account.as_str()))?;
                if qty < 0 {
                    return Err(format!("账户 {} 的手数不能为负", input.account.as_str()));
                }
                out.push(AccountQty {
                    account: input.account.clone(),
                    qty,
                });
            }
            out
        }
    };

    Ok(shares)
}

fn require_total(req: &GroupOrderRequest) -> Result<i64, String> {
    match req.total_qty {
        Some(q) if q > 0 => Ok(q),
        _ => Err("该分配策略需要 total_qty > 0".into()),
    }
}

fn direction_sign(direction: Direction) -> i64 {
    match direction {
        Direction::Buy => 1,
        Direction::Sell => -1,
    }
}

/// 最大余额法拆分手数：`Σ 结果 == total`，权重全 0 时返回错误。
fn distribute(
    total: i64,
    weights: &[u64],
    accounts: &[AccountId],
) -> Result<Vec<AccountQty>, String> {
    if total <= 0 {
        return Err("总手数必须大于 0".into());
    }
    let sum: u128 = weights.iter().map(|w| u128::from(*w)).sum();
    if sum == 0 {
        return Err("权重全为 0，无法分配".into());
    }
    let total_u = total as u128;
    let mut qtys: Vec<i64> = Vec::with_capacity(weights.len());
    let mut remainders: Vec<(u128, usize)> = Vec::with_capacity(weights.len());
    let mut assigned: i64 = 0;
    for (i, w) in weights.iter().enumerate() {
        let product = total_u * u128::from(*w);
        let q = (product / sum) as i64;
        assigned += q;
        qtys.push(q);
        remainders.push((product % sum, i));
    }
    let mut leftover = total - assigned;
    remainders.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    for (_, idx) in remainders {
        if leftover <= 0 {
            break;
        }
        qtys[idx] += 1;
        leftover -= 1;
    }

    Ok(accounts
        .iter()
        .cloned()
        .zip(qtys)
        .map(|(account, qty)| AccountQty { account, qty })
        .collect())
}

/// 预检通过的账户：会话、可用资金与当前净持仓。
struct Ready {
    account: AccountId,
    session: Arc<AccountSession>,
    input: AllocationInput,
}

/// 群组下单编排：分配 → 逐户提交 → 交给 `GroupTracker` 跟踪。
pub struct GroupFanOut<'a> {
    hub: &'a MultiAccountService,
    tracker: Option<&'a GroupTracker>,
    guard: Option<&'a GlobalRiskGuard>,
    journal: Option<&'a GroupJournal>,
}

impl<'a> GroupFanOut<'a> {
    pub fn new(hub: &'a MultiAccountService) -> Self {
        GroupFanOut {
            hub,
            tracker: None,
            guard: None,
            journal: None,
        }
    }

    /// 附带父单跟踪器：提交成功后自动登记，供界面轮询进度。
    pub fn with_tracker(mut self, tracker: &'a GroupTracker) -> Self {
        self.tracker = Some(tracker);
        self
    }

    /// 附带全局风控闸：逐子单校验频率、总保证金比、日亏损与组预算。
    pub fn with_guard(mut self, guard: &'a GlobalRiskGuard) -> Self {
        self.guard = Some(guard);
        self
    }

    /// 附带群组审计日志：每次父单进度追加一行，保留请求原文。
    pub fn with_journal(mut self, journal: &'a GroupJournal) -> Self {
        self.journal = Some(journal);
        self
    }

    /// 提交群组单：单户失败只记录拒绝原因，整批继续。
    ///
    /// 返回提交当下的父单进度：成功子单为 `Working`，预检/软拒单子单为
    /// `Rejected` 并进入 `rejected` 清单；持仓成交由 `GroupTracker` 后续折算。
    pub fn submit(&self, req: GroupOrderRequest) -> Result<GroupProgress, String> {
        if req.group_tag.trim().is_empty() {
            return Err("群组标签不能为空".into());
        }
        if req.accounts.is_empty() {
            return Err("群组账户不能为空".into());
        }
        if let Some(tracker) = self.tracker {
            tracker.reserve(&req.group_tag)?;
        }

        // 1. 逐户预检：不可交易的账户直接拒绝，不参与分配（避免吞掉手数）。
        let mut ready: Vec<Ready> = Vec::new();
        let mut children: Vec<GroupChildOrder> = Vec::new();
        let mut rejected: Vec<RejectedAccount> = Vec::new();
        for account in &req.accounts {
            match self.preflight(account, req.offset) {
                Ok(r) => ready.push(r),
                Err(reason) => {
                    children.push(rejected_child(account, reason.clone()));
                    rejected.push(RejectedAccount {
                        account: account.clone(),
                        reason,
                        source: RejectSource::Precheck,
                    });
                }
            }
        }

        if ready.is_empty() {
            let progress = GroupProgress {
                group_tag: req.group_tag.clone(),
                state: GroupOrderState::Rejected,
                total_qty: 0,
                filled_qty: 0,
                children,
                rejected,
            };
            self.publish(&progress);
            self.audit(&req, &progress);
            return Ok(progress);
        }

        // 2. 分配：只用可交易账户，保证手数不落到不可用账户上。
        let inputs: Vec<AllocationInput> = ready.iter().map(|r| r.input.clone()).collect();
        let allocations = match allocate(&req, &inputs) {
            Ok(list) => list,
            // 分配失败没有产生父单：释放预占标签，允许用户修正后复用同一标签。
            Err(e) => {
                if let Some(tracker) = self.tracker {
                    tracker.release(&req.group_tag);
                }
                return Err(e);
            }
        };
        let allocated_total: i64 = allocations.iter().map(|a| a.qty).sum();

        // 3. 逐户下单：软拒单（Ok(None)）与柜台报错都折算成拒绝原因。
        // 全局闸只汇总一次暴露值；逐子单校验，被拦账户记入拒绝清单。
        let global_exposure = self.guard.map(|_| exposure(self.hub));
        for (ready, alloc) in ready.iter().zip(allocations) {
            if alloc.qty == 0 {
                // 分配为 0 手的账户不下单，也不计为拒绝：只是本次没有它的份额。
                children.push(GroupChildOrder {
                    account: ready.account.clone(),
                    qty: 0,
                    filled_qty: 0,
                    state: GroupOrderState::Pending,
                    order_id: None,
                    reason: None,
                });
                continue;
            }
            if let (Some(guard), Some(exp)) = (self.guard, global_exposure.as_ref())
                && let Err(reason) = guard.check(exp, &req.group_tag, alloc.qty)
            {
                children.push(rejected_child(&ready.account, reason.clone()));
                rejected.push(RejectedAccount {
                    account: ready.account.clone(),
                    reason,
                    source: RejectSource::Precheck,
                });
                continue;
            }
            match self.place(ready, &req, alloc.qty) {
                Ok(order_id) => {
                    if let Some(guard) = self.guard {
                        guard.record_order(&req.group_tag, alloc.qty);
                    }
                    children.push(GroupChildOrder {
                        account: ready.account.clone(),
                        qty: alloc.qty,
                        filled_qty: 0,
                        state: GroupOrderState::Working,
                        order_id: Some(order_id),
                        reason: None,
                    })
                }
                Err((reason, source)) => {
                    children.push(rejected_child(&ready.account, reason.clone()));
                    rejected.push(RejectedAccount {
                        account: ready.account.clone(),
                        reason,
                        source,
                    });
                }
            }
        }

        let submitted_total: i64 = children
            .iter()
            .filter(|c| c.order_id.is_some())
            .map(|c| c.qty)
            .sum();
        let progress = GroupProgress {
            group_tag: req.group_tag.clone(),
            state: if submitted_total == 0 {
                GroupOrderState::Rejected
            } else {
                // 仍有成功子单即视为工作中；部分拒绝由跟踪阶段折算为 Mixed。
                GroupOrderState::Working
            },
            total_qty: allocated_total,
            filled_qty: 0,
            children,
            rejected,
        };
        self.publish(&progress);
        self.audit(&req, &progress);
        Ok(progress)
    }

    /// 预检：会话存在、运行中、非失败态；开仓额外要求行情未断流。
    fn preflight(&self, account: &AccountId, offset: Offset) -> Result<Ready, String> {
        let session = self
            .hub
            .find(Some(account.as_str()))
            .ok_or_else(|| format!("账户 {} 未接入交易会话", account.as_str()))?;
        let snap = session.snapshot();
        if !snap.running {
            return Err(format!("账户 {} 的会话未运行", account.as_str()));
        }
        match snap.state {
            AccountSessionState::Failed | AccountSessionState::Stopped => {
                return Err(format!(
                    "账户 {} 的会话状态为 {}",
                    account.as_str(),
                    snap.state.as_str()
                ));
            }
            AccountSessionState::Degraded if offset == Offset::Open => {
                return Err(format!("账户 {} 行情断流，已暂停开仓", account.as_str()));
            }
            _ => {}
        }
        let live = snap
            .live
            .ok_or_else(|| format!("账户 {} 暂无资金快照", account.as_str()))?;
        let available = live.account.available;
        let net_lots = live.positions.iter().map(position_lots).sum();
        Ok(Ready {
            account: account.clone(),
            session,
            input: AllocationInput {
                account: account.clone(),
                available,
                net_lots,
            },
        })
    }

    fn place(
        &self,
        ready: &Ready,
        req: &GroupOrderRequest,
        qty: i64,
    ) -> Result<OrderId, (String, RejectSource)> {
        if ready.input.available <= Money::ZERO && req.offset == Offset::Open {
            return Err((
                format!("账户 {} 可用资金不足", ready.account.as_str()),
                RejectSource::Precheck,
            ));
        }
        let order = build_order(
            &req.instrument,
            req.direction,
            req.offset,
            req.order_type,
            req.price,
            qty,
            &req.group_tag,
        )
        .map_err(|e| (e, RejectSource::Precheck))?;
        let placed = ready
            .session
            .service(|s| s.place(order).map_err(|e| e.to_string()))
            .map_err(|e| (e, RejectSource::SoftReject))?;
        match placed {
            Some(id) => Ok(id),
            None => Err((
                ready
                    .session
                    .snapshot()
                    .live
                    .and_then(|live| live.last_reject)
                    .unwrap_or_else(|| "本地风控拒单".into()),
                RejectSource::SoftReject,
            )),
        }
    }

    fn publish(&self, progress: &GroupProgress) {
        if let Some(tracker) = self.tracker {
            tracker.record(progress.clone());
        }
    }

    /// 写群组审计：失败只记日志，不回滚已提交子单。
    fn audit(&self, req: &GroupOrderRequest, progress: &GroupProgress) {
        let Some(journal) = self.journal else {
            return;
        };
        if let Err(e) = journal.record(req, progress) {
            tracing::warn!(group_tag = %req.group_tag, error = %e, "群组审计写入失败");
        }
    }
}

fn rejected_child(account: &AccountId, reason: String) -> GroupChildOrder {
    GroupChildOrder {
        account: account.clone(),
        qty: 0,
        filled_qty: 0,
        state: GroupOrderState::Rejected,
        order_id: None,
        reason: Some(reason),
    }
}

fn position_lots(p: &yixin_core::Position) -> i64 {
    let qty = p.today_qty + p.yesterday_qty;
    match p.side {
        yixin_core::Side::Long => qty,
        yixin_core::Side::Short => -qty,
    }
}

#[allow(clippy::too_many_arguments)]
fn build_order(
    instrument: &InstrumentId,
    direction: Direction,
    offset: Offset,
    order_type: OrderType,
    price: Option<yixin_core::Price>,
    qty: i64,
    group_tag: &str,
) -> Result<OrderRequest, String> {
    let order = match order_type {
        OrderType::Limit | OrderType::FAK | OrderType::FOK => {
            let price = price.ok_or("限价单缺少委托价")?;
            OrderRequest::limit(instrument.clone(), direction, offset, price, qty)
        }
        OrderType::Market => OrderRequest::market(instrument.clone(), direction, offset, qty),
        OrderType::Stop | OrderType::StopLimit => {
            return Err("群组下单暂不支持条件单，请改用限价或市价".into());
        }
    };
    Ok(order.with_combo(Some(group_tag.to_string())))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(raw: &str) -> AccountId {
        AccountId::new(raw).unwrap()
    }

    fn base(policy: AllocationPolicy) -> GroupOrderRequest {
        GroupOrderRequest {
            instrument: "SHFE.rb2601".parse().unwrap(),
            direction: Direction::Buy,
            offset: Offset::Open,
            price: Some(yixin_core::Price(3000)),
            order_type: OrderType::Limit,
            accounts: vec![account("alpha"), account("beta"), account("gamma")],
            policy,
            total_qty: Some(7),
            per_account: None,
            target_positions: None,
            group_tag: "grp-test".into(),
        }
    }

    fn inputs(available: &[i64]) -> Vec<AllocationInput> {
        let names = ["alpha", "beta", "gamma"];
        available
            .iter()
            .enumerate()
            .map(|(i, cents)| AllocationInput {
                account: account(names[i]),
                available: Money(*cents),
                net_lots: 0,
            })
            .collect()
    }

    #[test]
    fn 等手数按账户顺序补齐余数() {
        let req = base(AllocationPolicy::EqualLots);
        let got = allocate(&req, &inputs(&[0, 0, 0])).unwrap();
        let qtys: Vec<i64> = got.iter().map(|a| a.qty).collect();
        assert_eq!(qtys, vec![3, 2, 2], "7 手分 3 户：余数按账户顺序逐户 +1");
        assert_eq!(got.iter().map(|a| a.qty).sum::<i64>(), 7);
    }

    #[test]
    fn 资金比例按可用资金拆分且合计守恒() {
        let mut req = base(AllocationPolicy::CapitalRatio);
        req.total_qty = Some(10);
        let got = allocate(&req, &inputs(&[100, 300, 0])).unwrap();
        let qtys: Vec<i64> = got.iter().map(|a| a.qty).collect();
        assert_eq!(qtys, vec![3, 7, 0], "可用资金1:3 → 2.5:7.5 取整后补齐");
        assert_eq!(qtys.iter().sum::<i64>(), 10);
    }

    #[test]
    fn 净持仓配平拒绝反向下单() {
        let mut req = base(AllocationPolicy::PositionDelta);
        req.direction = Direction::Buy;
        req.target_positions = Some(vec![
            AccountQty {
                account: account("alpha"),
                qty: 2,
            },
            AccountQty {
                account: account("beta"),
                qty: 1,
            },
            AccountQty {
                account: account("gamma"),
                qty: 0,
            },
        ]);
        let size = inputs(&[0, 0, 0]);
        // alpha 现有 0 手 → 买 2；beta 现有 3 手 → 目标 1 手 = 卖出 2 手，方向冲突。
        let mut conflicted = size.clone();
        conflicted[1].net_lots = 3;
        let err = allocate(&req, &conflicted).unwrap_err();
        assert!(err.contains("反向下单"), "{err}");

        let ok = allocate(&req, &size).unwrap();
        assert_eq!(ok.iter().map(|a| a.qty).collect::<Vec<_>>(), vec![2, 1, 0]);
    }

    #[test]
    fn 手动分配缺少账户即整单失败() {
        let mut req = base(AllocationPolicy::Manual);
        req.per_account = Some(vec![AccountQty {
            account: account("alpha"),
            qty: 1,
        }]);
        let err = allocate(&req, &inputs(&[0, 0, 0])).unwrap_err();
        assert!(err.contains("缺少手数"), "{err}");
    }

    #[test]
    fn 固定权重缺失也整单失败() {
        let mut req = base(AllocationPolicy::FixedWeights {
            weights: vec![yixin_core::group::AccountWeight {
                account: account("alpha"),
                weight: 1,
            }],
        });
        req.total_qty = Some(3);
        let err = allocate(&req, &inputs(&[0, 0, 0])).unwrap_err();
        assert!(err.contains("缺少固定权重"), "{err}");
    }

    #[test]
    fn 缺总手数被拒绝() {
        let mut req = base(AllocationPolicy::EqualLots);
        req.total_qty = None;
        let err = allocate(&req, &inputs(&[0, 0, 0])).unwrap_err();
        assert!(err.contains("total_qty"), "{err}");
    }
}
