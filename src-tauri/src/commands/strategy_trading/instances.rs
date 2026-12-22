//! 策略实例管理：新增/移除/启停/重载/改参，以及实例配置的持久化与恢复。

#![cfg(feature = "strategy")]

use tauri::State;
use yixin_desktop::commands::strategy_trading as st;
use yixin_engine::StrategyInstanceView;
use yixin_scope_app::{SessionRequest, StrategyInstanceSpec};
use yixin_scope_mod_strategy_trading::TradingService;

use crate::state::{err, AppState};

pub(crate) fn session_instruments(state: &AppState, req: &SessionRequest) -> Vec<String> {
    st::session_instruments(state.core(), req)
}

pub(crate) fn restore_instances(state: &AppState, service: &TradingService) {
    st::restore_instances(state.core(), service)
}

#[tauri::command]
pub(crate) fn strategy_instance_add(
    state: State<'_, AppState>,
    spec: StrategyInstanceSpec,
    account: Option<String>,
) -> Result<StrategyInstanceView, String> {
    st::strategy_instance_add(state.core(), &*state, spec, account)
}

#[tauri::command]
pub(crate) fn strategy_instance_add_source(
    state: State<'_, AppState>,
    spec: StrategyInstanceSpec,
    source: String,
    account: Option<String>,
) -> Result<StrategyInstanceView, String> {
    st::strategy_instance_add_source(state.core(), &*state, spec, source, account)
}

#[tauri::command]
pub(crate) fn strategy_instance_remove(
    state: State<'_, AppState>,
    id: u64,
    account: Option<String>,
) -> Result<(), String> {
    st::strategy_instance_remove(state.core(), &*state, id, account)
}

#[tauri::command]
pub(crate) fn strategy_instance_set_enabled(
    state: State<'_, AppState>,
    id: u64,
    enabled: bool,
    account: Option<String>,
) -> Result<(), String> {
    st::strategy_instance_set_enabled(state.core(), &*state, id, enabled, account)
}

#[tauri::command]
pub(crate) fn strategy_instance_reload(
    state: State<'_, AppState>,
    id: u64,
    account: Option<String>,
) -> Result<StrategyInstanceView, String> {
    st::strategy_instance_reload(state.core(), &*state, id, account)
}

#[tauri::command]
pub(crate) fn strategy_instance_set_params(
    state: State<'_, AppState>,
    id: u64,
    params: std::collections::HashMap<String, yixin_core::ParamValue>,
    account: Option<String>,
) -> Result<StrategyInstanceView, String> {
    st::strategy_instance_set_params(state.core(), &*state, id, params, account)
}

#[tauri::command]
pub(crate) fn saved_instance_specs(state: State<'_, AppState>) -> Vec<StrategyInstanceSpec> {
    st::saved_specs(state.core())
}

/* ------------------------- M1 策略模板批量应用 ------------------------- */

/// 模板应用入参：同一份策略参数套用到多个账户，可选按可用资金缩放手数。
#[derive(Debug, serde::Deserialize, ts_rs::TS)]
pub(crate) struct TemplateApplyInput {
    /// 模板：策略、合约与参数（不含账户）。
    pub spec: StrategyInstanceSpec,
    /// 目标账户清单。
    pub accounts: Vec<String>,
    /// 需要按可用资金缩放的数值参数名；留空表示各账户同参数。
    #[serde(default)]
    pub scale_param: Option<String>,
    /// 缩放系数：值 = 模板值 × (本账户可用 / 目标账户最大可用) × factor。
    #[serde(default = "default_factor")]
    pub factor: f64,
}

fn default_factor() -> f64 {
    1.0
}

/// 单个账户的应用结果。
#[derive(Debug, serde::Serialize, ts_rs::TS)]
pub(crate) struct TemplateApplied {
    pub account: String,
    pub instance_id: u64,
    /// 缩放后的参数值；未缩放时为模板原值。
    pub param_value: Option<f64>,
}

/// 模板应用结果：单账户失败只记录，不阻断其他账户。
#[derive(Debug, serde::Serialize, ts_rs::TS)]
pub(crate) struct TemplateApplyReport {
    pub applied: Vec<TemplateApplied>,
    pub failed: Vec<String>,
}

/// M1 策略模板：同参数应用到 N 账户，每账户实例独立运行。
///
/// 只做「参数套用 + 手数缩放」，不让引擎内策略跨账户下单；
/// 缩放比例按各账户当前可用资金相对目标账户最大值计算。
#[tauri::command]
pub(crate) fn strategy_template_apply(
    state: State<'_, AppState>,
    input: TemplateApplyInput,
) -> Result<TemplateApplyReport, String> {
    if input.accounts.is_empty() {
        return Err("至少选择一个目标账户".into());
    }
    if !input.factor.is_finite() || input.factor <= 0.0 {
        return Err("缩放系数必须是大于 0 的有限数字".into());
    }
    yixin_scope_mod_strategy_trading::ensure_allowed(&state.paths, &input.spec.strategy)
        .map_err(err)?;
    if input.spec.instruments.is_empty() {
        return Err("模板至少需要一个合约".into());
    }

    // 缩放基准：目标账户当前可用资金的最大值（读不到快照的账户按 0 计）。
    let mut available: Vec<(String, i64)> = Vec::with_capacity(input.accounts.len());
    for name in &input.accounts {
        let cents = state
            .session(Some(name.as_str()))
            .ok()
            .and_then(|s| s.snapshot().live)
            .map(|live| live.account.available.cents())
            .unwrap_or(0);
        available.push((name.clone(), cents));
    }
    let max_available = available.iter().map(|(_, c)| *c).max().unwrap_or(0);

    let mut report = TemplateApplyReport {
        applied: Vec::new(),
        failed: Vec::new(),
    };
    for (name, cents) in available {
        let mut spec = input.spec.clone();
        let mut param_value = None;
        if let Some(param) = input
            .scale_param
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
        {
            let base = spec
                .params
                .get(param)
                .and_then(|v| v.as_f64())
                .ok_or_else(|| format!("参数 {param} 不存在或不是数值，无法按资金缩放"))?;
            if max_available <= 0 {
                return Err("目标账户可用资金全为 0，无法按资金缩放".into());
            }
            let ratio = cents.max(0) as f64 / max_available as f64;
            // 整数参数（手数）保持整数口径：缩放后四舍五入，不小于 1。
            let scaled = if base.fract() == 0.0 {
                (base * ratio * input.factor).round().max(1.0)
            } else {
                (base * ratio * input.factor * 100.0).round() / 100.0
            };
            spec.params
                .insert(param.to_string(), yixin_core::ParamValue::Number(scaled));
            param_value = Some(scaled);
        }
        let outcome = (|| -> Result<u64, String> {
            let session = state.session(Some(name.as_str()))?;
            let instrument = spec.instruments.first().cloned().unwrap_or_default();
            let strategy = state
                .registry
                .build(&spec.strategy, &instrument, &spec.params, &state.paths)
                .map_err(err)?;
            session.service(|service| {
                let view = service
                    .add_instance(spec, state.specs(), strategy)
                    .map_err(err)?;
                st::persist_instances(state.core(), service)?;
                Ok(view.id)
            })
        })();
        match outcome {
            Ok(instance_id) => report.applied.push(TemplateApplied {
                account: name,
                instance_id,
                param_value,
            }),
            Err(e) => report.failed.push(format!("{name}：{e}")),
        }
    }
    Ok(report)
}
