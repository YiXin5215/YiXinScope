//! 群组下单命令：一带多提交、父单进度、整组撤单与全账户聚合视图。
//!
//! 壳层只做输入整形（元 → tick 整数、字符串 → 枚举）与状态读取；
//! 分配、预检、软拒单与子单跟踪都在 `yixin_scope_mod_multi_account` 内完成。

use serde::Deserialize;
use tauri::State;
use yixin_core::group::{AccountQty, AllocationPolicy, GroupOrderRequest};
use yixin_core::{AccountId, Direction, InstrumentId, Offset, OrderType};
use yixin_scope_app::GroupProgress;
use yixin_scope_mod_multi_account::{
    aggregate, exposure, flatten_all, AggregateSnapshot, GlobalFlattenReport, GlobalRiskLimits,
    GlobalRiskStatus, GroupCancelReport, GroupFanOut,
};

use crate::state::{err, AppState};

/// 前端群组下单入参：价格以「元」传入，后端按合约 tick 整数化。
#[derive(Debug, Deserialize, ts_rs::TS)]
pub(crate) struct GroupOrderInput {
    pub instrument: String,
    #[ts(type = "\"buy\" | \"sell\"")]
    pub direction: String,
    #[ts(type = "\"open\" | \"close\" | \"close_today\" | \"close_yesterday\"")]
    pub offset: String,
    #[serde(default)]
    pub price: Option<f64>,
    pub order_type: OrderType,
    pub accounts: Vec<String>,
    pub policy: AllocationPolicy,
    #[serde(default)]
    pub total_qty: Option<i64>,
    #[serde(default)]
    pub per_account: Option<Vec<AccountQty>>,
    #[serde(default)]
    pub target_positions: Option<Vec<AccountQty>>,
    /// 父单标签：留空时由后端生成 `grp-<时间戳>`。
    #[serde(default)]
    pub group_tag: Option<String>,
}

#[tauri::command]
pub(crate) fn place_group_order(
    state: State<'_, AppState>,
    req: GroupOrderInput,
) -> Result<GroupProgress, String> {
    if req.accounts.is_empty() {
        return Err("群组至少需要一个账户".into());
    }
    let instrument: InstrumentId = req
        .instrument
        .parse()
        .map_err(|e| format!("合约非法 {}: {e}", req.instrument))?;
    let direction = match req.direction.as_str() {
        "buy" => Direction::Buy,
        "sell" => Direction::Sell,
        other => return Err(format!("方向非法: {other}（buy/sell）")),
    };
    let offset = match req.offset.as_str() {
        "open" => Offset::Open,
        "close" => Offset::Close,
        "close_today" => Offset::CloseToday,
        "close_yesterday" => Offset::CloseYesterday,
        other => return Err(format!("开平非法: {other}")),
    };
    // 价格先过最小变动价位校验：宁可整单拒绝，也不逐个账户默默改价。
    let price = match req.price.filter(|p| *p > 0.0) {
        Some(p) => Some(super::aligned_price(
            state.specs().tick_size(&instrument),
            p,
            "委托价",
            &req.instrument,
        )?),
        None => None,
    };
    let mut accounts = Vec::with_capacity(req.accounts.len());
    for name in &req.accounts {
        accounts.push(AccountId::new(name).map_err(|e| format!("账户名非法 {name}: {e}"))?);
    }
    let group_tag = req
        .group_tag
        .map(|tag| tag.trim().to_string())
        .filter(|tag| !tag.is_empty())
        .unwrap_or_else(|| format!("grp-{}", chrono::Local::now().format("%Y%m%d-%H%M%S")));

    let request = GroupOrderRequest {
        instrument,
        direction,
        offset,
        price,
        order_type: req.order_type,
        accounts,
        policy: req.policy,
        total_qty: req.total_qty,
        per_account: req.per_account,
        target_positions: req.target_positions,
        group_tag,
    };
    GroupFanOut::new(&state.multi)
        .with_tracker(&state.group_tracker)
        .with_guard(&state.global_risk)
        .with_journal(&state.group_journal)
        .submit(request)
        .map_err(err)
}

/// 单个父单的最新进度；标签不存在时返回 `None`。
#[tauri::command]
pub(crate) fn group_progress(
    state: State<'_, AppState>,
    group_tag: String,
) -> Result<Option<GroupProgress>, String> {
    Ok(state.group_tracker.progress(&state.multi, &group_tag))
}

/// 全部父单进度（按标签升序），供群组页轮询。
#[tauri::command]
pub(crate) fn group_orders(state: State<'_, AppState>) -> Result<Vec<GroupProgress>, String> {
    Ok(state.group_tracker.list(&state.multi))
}

/// 整组撤单：只撤活动子单，终态子单跳过。
#[tauri::command]
pub(crate) fn cancel_group(
    state: State<'_, AppState>,
    group_tag: String,
) -> Result<GroupCancelReport, String> {
    state
        .group_tracker
        .cancel(&state.multi, &group_tag)
        .map_err(err)
}

/// 全账户聚合视图：总权益、可用、占用率与净持仓。
#[tauri::command]
pub(crate) fn aggregate_snapshot(state: State<'_, AppState>) -> Result<AggregateSnapshot, String> {
    Ok(aggregate(&state.multi))
}

/// 全局风控状态：阈值、当前暴露、最近一秒报单数与拦截记录。
#[tauri::command]
pub(crate) fn global_risk_status(state: State<'_, AppState>) -> Result<GlobalRiskStatus, String> {
    Ok(state.global_risk.status(exposure(&state.multi)))
}

/// 运行时调整全局阈值：只影响后续请求，不回溯已下单子单。
#[tauri::command]
pub(crate) fn set_global_risk_limits(
    state: State<'_, AppState>,
    limits: GlobalRiskLimits,
) -> Result<GlobalRiskStatus, String> {
    if limits.max_gross_margin_pct < 0.0 || !limits.max_gross_margin_pct.is_finite() {
        return Err("全局保证金占用率上限必须是非负数".into());
    }
    if limits.max_daily_loss < yixin_core::Money::ZERO {
        return Err("全局日亏损上限不能为负".into());
    }
    if limits.max_group_lots < 0 {
        return Err("单组手数预算不能为负".into());
    }
    state.global_risk.set_limits(limits);
    Ok(state.global_risk.status(exposure(&state.multi)))
}

/// 清除全局拦截记录（组预算累计不动）。
#[tauri::command]
pub(crate) fn clear_global_risk_trips(
    state: State<'_, AppState>,
) -> Result<GlobalRiskStatus, String> {
    state.global_risk.clear_trips();
    Ok(state.global_risk.status(exposure(&state.multi)))
}

/// 全局紧急全平：逐账户市价平掉全部持仓。
///
/// `confirm` 必须显式传 `true`：跨账户平仓不可撤销，调用方需先二次确认。
#[tauri::command]
pub(crate) fn global_flatten_all(
    state: State<'_, AppState>,
    confirm: bool,
) -> Result<GlobalFlattenReport, String> {
    if !confirm {
        return Err("全局紧急全平需要二次确认".into());
    }
    Ok(flatten_all(&state.multi))
}
