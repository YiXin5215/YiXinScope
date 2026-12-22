//! 交易归档与合规日志（只读查询与导出）。

use tauri::State;
use yixin_desktop::commands::strategy_trading::compliance as shared;

use crate::state::AppState;

#[tauri::command]
pub(crate) fn journal_index(
    state: State<'_, AppState>,
) -> Result<Vec<yixin_scope_mod_strategy_trading::JournalArchive>, String> {
    shared::journal_index(state.core())
}

#[tauri::command]
pub(crate) fn trade_journal(
    state: State<'_, AppState>,
    account: String,
    day: String,
    limit: Option<usize>,
) -> Result<Vec<yixin_core::Trade>, String> {
    shared::trade_journal(state.core(), account, day, limit)
}

#[tauri::command]
pub(crate) fn order_journal(
    state: State<'_, AppState>,
    account: String,
    day: String,
    limit: Option<usize>,
) -> Result<Vec<yixin_scope_mod_strategy_trading::OrderEvent>, String> {
    shared::order_journal(state.core(), account, day, limit)
}

#[tauri::command]
pub(crate) fn trade_journal_export(
    state: State<'_, AppState>,
    account: String,
    day: String,
) -> Result<String, String> {
    shared::trade_journal_export(state.core(), account, day)
}

#[tauri::command]
pub(crate) fn order_journal_export(
    state: State<'_, AppState>,
    account: String,
    day: String,
) -> Result<String, String> {
    shared::order_journal_export(state.core(), account, day)
}

#[tauri::command]
pub(crate) fn compliance_index(
    state: State<'_, AppState>,
) -> Result<Vec<yixin_scope_mod_strategy_trading::JournalArchive>, String> {
    shared::compliance_index(state.core())
}

#[tauri::command]
pub(crate) fn compliance_day(
    state: State<'_, AppState>,
    account: String,
    day: String,
    limit: Option<usize>,
) -> Result<Vec<yixin_scope_mod_strategy_trading::ComplianceEntry>, String> {
    shared::compliance_day(state.core(), account, day, limit)
}

#[tauri::command]
pub(crate) fn compliance_export(
    state: State<'_, AppState>,
    account: String,
    day: String,
) -> Result<String, String> {
    shared::compliance_export(state.core(), account, day)
}
