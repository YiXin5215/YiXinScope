//! 行情网关命令薄包装：实现位于 `yixin_desktop::commands::base::md`。

use tauri::{AppHandle, State};
use yixin_desktop::commands::base::md;

use crate::startup::Host;
use crate::state::AppState;

use yixin_desktop::commands::base::AccountInfo;

#[tauri::command]
pub(crate) fn list_accounts(state: State<'_, AppState>) -> Vec<AccountInfo> {
    md::list_accounts(state.core())
}

#[tauri::command]
pub(crate) fn md_start(
    app: AppHandle,
    state: State<'_, AppState>,
    instrument: String,
    account: Option<String>,
) -> Result<(), String> {
    md::md_start(Host(app), state.core(), instrument, account)
}

#[tauri::command]
pub(crate) fn md_stop(state: State<'_, AppState>) -> Result<(), String> {
    md::md_stop(state.core())
}

#[tauri::command]
pub(crate) fn md_subscribe(
    app: AppHandle,
    state: State<'_, AppState>,
    instrument: String,
    account: Option<String>,
) -> Result<(), String> {
    md::md_subscribe(&Host(app), state.core(), instrument, account)
}

#[tauri::command]
pub(crate) fn md_unsubscribe(
    app: AppHandle,
    state: State<'_, AppState>,
    instrument: String,
) -> Result<(), String> {
    md::md_unsubscribe(&Host(app), state.core(), instrument)
}
