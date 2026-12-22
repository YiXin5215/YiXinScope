//! 基础信息命令薄包装：实现位于 `yixin_desktop::commands::base::info`。

use tauri::State;
use yixin_core::{InstrumentSpec, RuntimeMetrics, SystemHealth};

use crate::state::AppState;

pub(crate) use yixin_desktop::commands::base::{AppInfo, OptionGreeks};

#[tauri::command]
pub(crate) fn app_info(state: State<'_, AppState>) -> AppInfo {
    yixin_desktop::commands::base::app_info(state.core(), env!("CARGO_PKG_VERSION"))
}

#[tauri::command]
pub(crate) fn list_modules(state: State<'_, AppState>) -> Vec<String> {
    yixin_desktop::commands::base::list_modules(state.core())
}

#[tauri::command]
pub(crate) fn list_instruments(state: State<'_, AppState>) -> Vec<InstrumentSpec> {
    yixin_desktop::commands::base::list_instruments(state.core())
}

#[tauri::command]
pub(crate) fn instrument_spec(
    state: State<'_, AppState>,
    instrument: String,
) -> Option<InstrumentSpec> {
    yixin_desktop::commands::base::instrument_spec(state.core(), instrument)
}

#[tauri::command]
pub(crate) fn option_greeks(
    state: State<'_, AppState>,
    instrument: String,
    forward: f64,
    volatility: Option<f64>,
    risk_free_rate: Option<f64>,
    market_price: Option<f64>,
    as_of: Option<String>,
) -> Result<OptionGreeks, String> {
    yixin_desktop::commands::base::option_greeks(
        state.core(),
        instrument,
        forward,
        volatility,
        risk_free_rate,
        market_price,
        as_of,
    )
}

#[tauri::command]
pub(crate) fn system_health(state: State<'_, AppState>) -> SystemHealth {
    yixin_desktop::commands::base::system_health(state.core())
}

#[tauri::command]
pub(crate) fn runtime_metrics(state: State<'_, AppState>) -> RuntimeMetrics {
    yixin_desktop::commands::base::runtime_metrics(state.core())
}
