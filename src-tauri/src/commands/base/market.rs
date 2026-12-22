//! 行情命令薄包装：实现位于 `yixin_desktop::commands::base::market`。

use tauri::State;

use crate::state::AppState;

pub(crate) use yixin_desktop::commands::base::{MarketQuote, MarketView};

#[tauri::command]
pub(crate) fn market_overview(state: State<'_, AppState>) -> Result<Vec<MarketQuote>, String> {
    yixin_desktop::commands::base::market_overview(state.core())
}

#[tauri::command]
pub(crate) fn get_market(
    state: State<'_, AppState>,
    instrument: String,
    period: String,
    limit: Option<usize>,
) -> Result<MarketView, String> {
    yixin_desktop::commands::base::get_market(state.core(), instrument, period, limit)
}

#[tauri::command]
pub(crate) fn normalize_instrument(instrument: String) -> Result<String, String> {
    yixin_desktop::commands::base::normalize_instrument(instrument)
}
