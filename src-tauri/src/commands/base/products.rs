//! 品种信息命令薄包装：实现位于 `yixin_desktop::commands::base::products`。

use tauri::State;

use crate::state::AppState;

pub(crate) use yixin_desktop::commands::base::{ProductInput, ProductView};

#[tauri::command]
pub(crate) fn list_products(state: State<'_, AppState>) -> Result<Vec<ProductView>, String> {
    yixin_desktop::commands::base::list_products(state.core())
}

#[tauri::command]
pub(crate) fn save_product(
    state: State<'_, AppState>,
    product: ProductInput,
) -> Result<Vec<ProductView>, String> {
    yixin_desktop::commands::base::save_product(state.core(), product)
}
