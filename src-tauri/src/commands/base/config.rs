//! 应用配置命令薄包装：实现位于 `yixin_desktop::commands::base::config`。

use tauri::State;
use yixin_scope_app::AppConfig;

use crate::state::AppState;

#[tauri::command]
pub(crate) fn load_config(state: State<'_, AppState>) -> AppConfig {
    yixin_desktop::commands::base::load_config(state.core())
}

#[tauri::command]
pub(crate) fn save_config(state: State<'_, AppState>, config: AppConfig) -> Result<(), String> {
    // 先走共享实现（同步共享核心与交易会话阈值），再同步本端节点表。
    let result = yixin_desktop::commands::base::save_config(state.core(), config);
    if result.is_ok() {
        state.apply_config(&state.config());
    }
    result
}
