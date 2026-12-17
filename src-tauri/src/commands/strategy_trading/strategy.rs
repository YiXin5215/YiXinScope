//! 策略管理：源码、版本管理与数据质量检查。

#[cfg(feature = "strategy")]
use std::collections::HashMap;

use tauri::State;

use crate::state::{err, AppState};

#[cfg(feature = "strategy")]
#[tauri::command]
pub(crate) fn list_strategies(
    state: State<'_, AppState>,
) -> Result<Vec<yixin_scope_app::StrategyInfo>, String> {
    state.strategies().list().map_err(err)
}

#[cfg(feature = "strategy")]
#[tauri::command]
pub(crate) fn strategy_param_defaults(
    state: State<'_, AppState>,
    name: String,
) -> Result<HashMap<String, f64>, String> {
    state.strategies().param_defaults(&name).map_err(err)
}

/// 参数声明（名称/类型/默认值）：参数表单据此决定数字框还是文本框。
#[cfg(feature = "strategy")]
#[tauri::command]
pub(crate) fn strategy_param_schema(
    state: State<'_, AppState>,
    name: String,
) -> Result<Vec<yixin_scope_app::ScriptParamSpec>, String> {
    state.strategies().param_schema(&name).map_err(err)
}

#[cfg(feature = "strategy")]
#[tauri::command]
pub(crate) fn read_strategy(state: State<'_, AppState>, name: String) -> Result<String, String> {
    state.strategies().source(&name).map_err(err)
}

#[cfg(feature = "strategy")]
#[tauri::command]
pub(crate) fn save_strategy(
    state: State<'_, AppState>,
    name: String,
    source: String,
) -> Result<yixin_scope_app::StrategyVersion, String> {
    state.strategies().save(&name, &source).map_err(err)
}

#[tauri::command(async)]
pub(crate) fn check_quality(
    state: State<'_, AppState>,
    instrument: String,
    period: String,
) -> Result<yixin_data::QualityReport, String> {
    state.data().quality(&instrument, &period).map_err(err)
}
