//! 基础模块命令：应用信息、配置、品种、数据、行情与行情网关。

mod config;
mod data;
mod info;
mod market;
mod md;
mod products;

pub(crate) use config::*;
pub(crate) use data::*;
pub(crate) use info::*;
pub(crate) use market::*;
pub(crate) use md::*;
pub(crate) use products::*;

/// 本组命令名。
pub(crate) fn names() -> &'static [&'static str] {
    &[
        // info
        "app_info",
        "list_modules",
        "system_health",
        "runtime_metrics",
        "list_instruments",
        "instrument_spec",
        "option_greeks",
        // products
        "list_products",
        "save_product",
        // config
        "load_config",
        "save_config",
        // data
        "data_revision",
        "validate_store_all",
        "dataset_readiness",
        "tick_overview",
        "list_dataset_infos",
        "delete_dataset",
        "delete_dataset_range",
        "clear_all_data",
        "export_dataset",
        "generate_mock",
        "import_csv",
        "import_csv_batch",
        "import_history",
        "update_from_sina",
        "cancel_data_task",
        "list_contracts",
        // market
        "market_overview",
        "get_market",
        "normalize_instrument",
        // md（行情网关与账户）
        "list_accounts",
        "md_start",
        "md_stop",
        "md_subscribe",
        "md_unsubscribe",
    ]
}
