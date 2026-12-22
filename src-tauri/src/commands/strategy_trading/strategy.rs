//! 策略管理：源码、版本管理与数据质量检查。

#[cfg(feature = "strategy")]
use std::collections::HashMap;

use tauri::State;
use yixin_desktop::commands::strategy_trading::strategy as shared;

use crate::state::AppState;

#[cfg(feature = "strategy")]
#[tauri::command]
pub(crate) fn list_strategies(
    state: State<'_, AppState>,
) -> Result<Vec<yixin_scope_app::StrategyInfo>, String> {
    shared::list_strategies(state.core())
}

#[cfg(feature = "strategy")]
#[tauri::command]
pub(crate) fn strategy_param_defaults(
    state: State<'_, AppState>,
    name: String,
) -> Result<HashMap<String, f64>, String> {
    shared::param_defaults(state.core(), name)
}

/// 参数声明（名称/类型/默认值）：参数表单据此决定数字框还是文本框。
#[cfg(feature = "strategy")]
#[tauri::command]
pub(crate) fn strategy_param_schema(
    state: State<'_, AppState>,
    name: String,
) -> Result<Vec<yixin_scope_app::ScriptParamSpec>, String> {
    shared::param_schema(state.core(), name)
}

#[cfg(feature = "strategy")]
#[tauri::command]
pub(crate) fn read_strategy(state: State<'_, AppState>, name: String) -> Result<String, String> {
    shared::read_strategy(state.core(), name)
}

#[cfg(feature = "strategy")]
#[tauri::command]
pub(crate) fn save_strategy(
    state: State<'_, AppState>,
    name: String,
    source: String,
) -> Result<yixin_scope_app::StrategyVersion, String> {
    shared::save_strategy(state.core(), name, source)
}

#[tauri::command(async)]
pub(crate) fn check_quality(
    state: State<'_, AppState>,
    instrument: String,
    period: String,
) -> Result<yixin_data::QualityReport, String> {
    shared::check_quality(state.core(), instrument, period)
}
