//! Tauri 命令层：按业务模块分组，每个文件只是对应模块服务层的薄壳。
//!
//! 命令按 Cargo 特性装配：`strategy` 启用策略源码/参数优化/策略实例；
//! 实时交易、回测与基础命令常驻。
//! `generate_handler!` 是编译期宏，无法运行时合并，这里分组注册后按命令名分发。

pub(crate) mod base;
pub(crate) mod strategy_trading;

pub(crate) use base::*;
pub(crate) use strategy_trading::*;

/// 汇总本构建启用的命令名，供启动日志与 debug 自检使用。
pub(crate) fn manifest() -> Vec<&'static str> {
    let mut names = base::names().to_vec();
    names.extend_from_slice(strategy_trading::names());
    #[cfg(feature = "strategy")]
    names.extend_from_slice(strategy_trading::CTA_NAMES);
    names
}

/// 两端共用命令：基础模块 + 实时交易/回测/数据质检。
fn shared_handler() -> impl Fn(tauri::ipc::Invoke<tauri::Wry>) -> bool + Send + Sync + 'static {
    tauri::generate_handler![
        // ---- 基础：信息 / 品种 / 配置 / 数据 / 行情 / 行情网关 ----
        app_info,
        list_modules,
        system_health,
        runtime_metrics,
        list_instruments,
        instrument_spec,
        option_greeks,
        list_products,
        save_product,
        load_config,
        save_config,
        data_revision,
        validate_store_all,
        dataset_readiness,
        tick_overview,
        list_dataset_infos,
        delete_dataset,
        delete_dataset_range,
        clear_all_data,
        export_dataset,
        generate_mock,
        import_csv,
        import_csv_batch,
        import_history,
        update_from_sina,
        cancel_data_task,
        list_contracts,
        market_overview,
        get_market,
        normalize_instrument,
        list_accounts,
        md_start,
        md_stop,
        md_subscribe,
        md_unsubscribe,
        // ---- 策略交易：数据质检 / 回测 / 实时交易 ----
        check_quality,
        run_backtest,
        cancel_backtest,
        export_report,
        start_paper,
        stop_trading,
        stop_all_trading,
        start_ctp_trading,
        list_sessions,
        md_groups,
        trading_snapshot,
        trading_poll,
        reconcile_now,
        place_order,
        spawn_algo,
        cancel_algo,
        resume_algo,
        portfolio_var,
        cancel_order,
        cancel_batch,
        modify_order,
        emergency_stop,
        resume_trading,
        close_position,
        set_position_stop,
        journal_index,
        order_journal,
        trade_journal,
        order_journal_export,
        trade_journal_export,
        compliance_index,
        compliance_day,
        compliance_export,
        latest_position_snapshot,
        list_position_snapshots,
        // ---- 群组下单与聚合视图 ----
        place_group_order,
        group_progress,
        group_orders,
        cancel_group,
        aggregate_snapshot,
        // ---- 全局风控（L2）----
        global_risk_status,
        set_global_risk_limits,
        clear_global_risk_trips,
        global_flatten_all,
    ]
}

/// 应用壳注册的命令处理器：先按命令名分发到特性专用的处理器，再落到共用命令。
pub(crate) fn handler() -> impl Fn(tauri::ipc::Invoke<tauri::Wry>) -> bool + Send + Sync + 'static {
    let shared = shared_handler();
    #[cfg(feature = "strategy")]
    let cta = strategy_trading::cta_handler();

    move |invoke| {
        #[cfg(feature = "strategy")]
        if strategy_trading::CTA_NAMES.contains(&invoke.message.command()) {
            return cta(invoke);
        }
        shared(invoke)
    }
}
