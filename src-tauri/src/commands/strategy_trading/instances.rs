//! 策略实例管理：新增/移除/启停/重载/改参，以及实例配置的持久化与恢复。

#![cfg(feature = "strategy")]

use tauri::State;
use yixin_scope_app::{SessionRequest, StrategyInstanceSpec};
use yixin_scope_engine::StrategyInstanceView;
use yixin_scope_mod_strategy_trading::{load_instance_specs, save_instance_specs, TradingService};

use crate::state::{err, AppState};

/* --------------------------- 策略实例管理 --------------------------- */

/// 实例配置持久化文件：会话启动时自动恢复。
fn instances_file(state: &AppState) -> std::path::PathBuf {
    state.paths.root().join("config").join("instances.json")
}

/// 已保存的实例配置（不依赖运行中的会话）。
fn saved_specs(state: &AppState) -> Vec<StrategyInstanceSpec> {
    load_instance_specs(&instances_file(state))
}

/// 会话订阅清单：主合约 + 自选（UI 带入）+ 已保存实例的合约，去重保序。
///
/// 实例合约自动并入，保证「重启会话后恢复的实例」不会因合约不在清单内被拒；
/// 自选存在前端 localStorage，后端看不到，只能由 UI 启动时带入。
pub(crate) fn session_instruments(state: &AppState, req: &SessionRequest) -> Vec<String> {
    let mut out = req.all_instruments();
    for spec in saved_specs(state) {
        for inst in spec.instruments {
            let inst = inst.trim();
            if !inst.is_empty() && !out.iter().any(|c| c == inst) {
                out.push(inst.to_string());
            }
        }
    }
    out
}

/// 把当前实例配置写入磁盘（add/remove/enable 成功后调用）。
fn persist_instances(state: &AppState, service: &TradingService) -> Result<(), String> {
    save_instance_specs(&instances_file(state), &service.instance_specs()).map_err(err)
}

/// 会话启动时恢复持久化实例：逐条尝试，单条失败只告警不阻断（实现在模块内）。
pub(crate) fn restore_instances(state: &AppState, service: &TradingService) {
    service.restore_instances(
        &instances_file(state),
        &state.registry,
        state.specs(),
        &state.paths,
    );
}

/// 添加策略实例：订阅校验 + 编译策略 + 入引擎，并持久化配置。
#[tauri::command]
pub(crate) fn strategy_instance_add(
    state: State<'_, AppState>,
    spec: StrategyInstanceSpec,
    account: Option<String>,
) -> Result<StrategyInstanceView, String> {
    // 转换护栏：原生策略未通过 `yixin-scope compare` 等价性对比前不得上线。
    yixin_scope_mod_strategy_trading::ensure_allowed(&state.paths, &spec.strategy).map_err(err)?;
    let instrument = spec.instruments.first().cloned().unwrap_or_default();
    let strategy = state
        .registry
        .build(&spec.strategy, &instrument, &spec.params, &state.paths)
        .map_err(err)?;
    let session = state.session(account.as_deref())?;
    session.service(|service| {
        let view = service
            .add_instance(spec, state.specs(), strategy)
            .map_err(err)?;
        persist_instances(&state, service)?;
        Ok(view)
    })
}

/// 添加「未保存脚本」实例（一键回放）：直接用编辑器内容编译。
///
/// 刻意不写 `instances.json`：重启后没有源码可恢复，持久化只会恢复出空策略。
#[tauri::command]
pub(crate) fn strategy_instance_add_source(
    state: State<'_, AppState>,
    spec: StrategyInstanceSpec,
    source: String,
    account: Option<String>,
) -> Result<StrategyInstanceView, String> {
    // 单合约口径：合约由实例清单决定，编译时强制注入脚本参数，不用源码里的默认合约。
    let instrument = spec.instruments.first().cloned().unwrap_or_default();
    let strategy = yixin_scope_mod_strategy_trading::compile_inline(
        &spec.strategy,
        &source,
        &instrument,
        &spec.params,
    )
    .map_err(err)?;
    let session = state.session(account.as_deref())?;
    session.service(|service| {
        service
            .add_instance(spec, state.specs(), strategy)
            .map_err(err)
    })
}

/// 移除策略实例：引擎摘除并同步持久化配置。
#[tauri::command]
pub(crate) fn strategy_instance_remove(
    state: State<'_, AppState>,
    id: u64,
    account: Option<String>,
) -> Result<(), String> {
    let session = state.session(account.as_deref())?;
    session.service(|service| {
        service.remove_instance(id).map_err(err)?;
        persist_instances(&state, service)?;
        Ok(())
    })
}

/// 启停策略实例：禁用后不再接收事件，已有持仓/挂单保持不变。
#[tauri::command]
pub(crate) fn strategy_instance_set_enabled(
    state: State<'_, AppState>,
    id: u64,
    enabled: bool,
    account: Option<String>,
) -> Result<(), String> {
    let session = state.session(account.as_deref())?;
    session.service(|service| {
        service.set_instance_enabled(id, enabled).map_err(err)?;
        persist_instances(&state, service)?;
        Ok(())
    })
}

/// 热加载实例策略：重新编译并全新初始化（指标重新预热、统计清零）。
///
/// 新策略初始化失败时保留旧策略不变，返回明确错误。
#[tauri::command]
pub(crate) fn strategy_instance_reload(
    state: State<'_, AppState>,
    id: u64,
    account: Option<String>,
) -> Result<StrategyInstanceView, String> {
    let session = state.session(account.as_deref())?;
    session.service(|service| {
        let spec = service
            .instance_spec(id)
            .ok_or_else(|| format!("策略实例 #{id} 不存在"))?;
        let instrument = spec.instruments.first().cloned().unwrap_or_default();
        let strategy = state
            .registry
            .build(&spec.strategy, &instrument, &spec.params, &state.paths)
            .map_err(err)?;
        service
            .reload_instance(id, strategy, state.registry.describe(&spec.strategy))
            .map_err(err)
    })
}

/// 修改实例参数：按新参数重建策略并热加载，成功后写回持久化配置。
///
/// `params` 与创建实例时同一口径（覆盖表，空表即回到策略默认值）；
/// 重建会重新预热指标并清零实例级统计，与「重载」一致。
#[tauri::command]
pub(crate) fn strategy_instance_set_params(
    state: State<'_, AppState>,
    id: u64,
    params: std::collections::HashMap<String, yixin_core::ParamValue>,
    account: Option<String>,
) -> Result<StrategyInstanceView, String> {
    if let Some((k, _)) = params
        .iter()
        .find(|(_, v)| v.as_f64().is_some_and(|n| !n.is_finite()))
    {
        return Err(format!("参数 {k} 的值不是有限数字"));
    }
    let session = state.session(account.as_deref())?;
    session.service(|service| {
        let mut spec = service
            .instance_spec(id)
            .ok_or_else(|| format!("策略实例 #{id} 不存在"))?;
        spec.params = params;
        let instrument = spec.instruments.first().cloned().unwrap_or_default();
        let strategy = state
            .registry
            .build(&spec.strategy, &instrument, &spec.params, &state.paths)
            .map_err(err)?;
        // 热加载失败会保留旧策略与旧统计，镜像配置也不动，避免“配置已改、跑的仍是旧参数”。
        let view = service
            .reload_instance(id, strategy, state.registry.describe(&spec.strategy))
            .map_err(err)?;
        service.update_instance_spec(id, spec).map_err(err)?;
        persist_instances(&state, service)?;
        Ok(view)
    })
}

/// 读取已保存的实例配置：会话参数里展示「自动订阅清单」用（无会话也可调用）。
#[tauri::command]
pub(crate) fn saved_instance_specs(state: State<'_, AppState>) -> Vec<StrategyInstanceSpec> {
    saved_specs(&state)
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
                persist_instances(&state, service)?;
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
