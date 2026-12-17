//! 数据管理：数据集列举、导入、删除与统计。

use tauri::{AppHandle, Emitter, State};

use crate::state::{err, AppState};

/// 数据变更广播：导入/删除/更新成功后发送，前端据此刷新各页。
#[derive(Debug, Clone, serde::Serialize, ts_rs::TS)]
pub(crate) struct DataChanged {
    /// 受影响的数据集 `<instrument>/<period>`；清理类操作可为空。
    pub dataset: Option<String>,
    /// 操作类型：`import_csv` / `import_history` / `update` /
    /// `generate` / `delete_dataset` / `delete_range` / `clear_all`。
    pub kind: String,
    /// 递增的数据修订号，前端可用它判断是否需要重新拉取。
    pub revision: u64,
    /// 本次写入/删除的 K 线数量。
    pub bars: Option<usize>,
}

/// 修订号自增并广播 `data-changed`；事件失败只记日志，不影响数据操作结果。
fn broadcast(
    app: &AppHandle,
    state: &AppState,
    kind: &str,
    dataset: Option<String>,
    bars: Option<usize>,
) {
    announce(app, state.hub.bump_revision(), kind, dataset, bars);
}

/// 用给定修订号广播：实时行情落盘线程等拿不到 `AppState` 的调用方使用。
pub(crate) fn announce(
    app: &AppHandle,
    revision: u64,
    kind: &str,
    dataset: Option<String>,
    bars: Option<usize>,
) {
    let payload = DataChanged {
        dataset,
        kind: kind.to_string(),
        revision,
        bars,
    };
    if let Err(e) = app.emit("data-changed", &payload) {
        tracing::warn!(error = %e, "data-changed 事件广播失败");
    }
}

/// 当前数据修订号：前端启动时对齐，之后靠 `data-changed` 事件增量刷新。
#[tauri::command]
pub(crate) fn data_revision(state: State<'_, AppState>) -> u64 {
    state.hub.revision()
}

/// 数据质量体检：重复时间戳、OHLC 非法、涨跌停越界、成交量为零、缺失交易日等。
#[tauri::command(async)]
pub(crate) fn validate_store_all(
    state: State<'_, AppState>,
    limit: Option<usize>,
) -> Result<yixin_scope_app::StoreQualityReport, String> {
    state.data().validate_store_all(limit).map_err(err)
}

/// 数据集就绪度预检：与回测门禁同一口径。
#[tauri::command]
pub(crate) fn dataset_readiness(
    state: State<'_, AppState>,
    instrument: String,
    period: String,
    from: Option<String>,
    to: Option<String>,
) -> Result<yixin_scope_app::DatasetReadiness, String> {
    let from = parse_opt_date(from, "起始日期")?;
    let to = parse_opt_date(to, "结束日期")?;
    state
        .data()
        .readiness(&instrument, &period, from, to)
        .map_err(err)
}

/// 实时 tick 采集概览：一个交易日、一个合约一行。
#[tauri::command]
pub(crate) fn tick_overview(
    state: State<'_, AppState>,
) -> Result<Vec<yixin_scope_app::TickDayInfo>, String> {
    state.data().tick_overview().map_err(err)
}

/// 数据管理页的列表：覆盖统计、缺口与占用空间一次返回。
#[tauri::command]
pub(crate) fn list_dataset_infos(
    state: State<'_, AppState>,
) -> Result<Vec<yixin_scope_app::DatasetDetail>, String> {
    state.data().dataset_infos().map_err(err)
}

#[tauri::command(async)]
pub(crate) fn delete_dataset(
    app: AppHandle,
    state: State<'_, AppState>,
    instrument: String,
    period: String,
) -> Result<yixin_scope_app::DeleteReport, String> {
    let report = state
        .data()
        .delete_dataset(&instrument, &period)
        .map_err(err)?;
    broadcast(
        &app,
        &state,
        "delete_dataset",
        Some(format!("{instrument}/{period}")),
        Some(report.bars_removed),
    );
    Ok(report)
}

/// 按区间删除；`dry_run` 为 true 时只返回影响统计。
#[tauri::command(async)]
pub(crate) fn delete_dataset_range(
    app: AppHandle,
    state: State<'_, AppState>,
    instrument: String,
    period: String,
    from: Option<String>,
    to: Option<String>,
    dry_run: Option<bool>,
) -> Result<yixin_scope_app::DeleteReport, String> {
    let from = parse_opt_date(from, "起始日期")?;
    let to = parse_opt_date(to, "结束日期")?;
    let dry_run = dry_run.unwrap_or(false);
    let report = state
        .data()
        .delete_range(&instrument, &period, from, to, dry_run)
        .map_err(err)?;
    if !dry_run {
        broadcast(
            &app,
            &state,
            "delete_range",
            Some(format!("{instrument}/{period}")),
            Some(report.bars_removed),
        );
    }
    Ok(report)
}

/// 清空行情数据库；`scope` 取 `all` / `bars` / `ticks`，`dry_run` 只返回影响统计。
///
/// tick 由实时行情线程落盘，运行中清空会不断重生：直接拒绝并提示先停行情。
#[tauri::command(async)]
pub(crate) fn clear_all_data(
    app: AppHandle,
    state: State<'_, AppState>,
    scope: Option<String>,
    dry_run: Option<bool>,
) -> Result<yixin_scope_app::ClearReport, String> {
    let scope = scope.unwrap_or_else(|| "all".to_string());
    let dry_run = dry_run.unwrap_or(false);
    let normalized = scope.trim().to_ascii_lowercase();
    let touches_ticks = normalized.is_empty() || matches!(normalized.as_str(), "all" | "ticks");
    if !dry_run && touches_ticks {
        let running = state
            .md
            .lock()
            .map(|guard| guard.is_some())
            .map_err(|_| "行情状态锁损坏（锁中毒）".to_string())?;
        if running {
            return Err("实时行情正在采集 tick，请先停止行情订阅，或只清空 K 线数据".into());
        }
    }
    let report = state.hub.clear_data(&scope, dry_run).map_err(err)?;
    if !dry_run {
        broadcast(&app, &state, "clear_all", None, Some(report.bars));
    }
    Ok(report)
}

/// 导出数据集为 CSV / Parquet；`path` 缺省写入工作区 `output/export/`。
#[tauri::command(async)]
pub(crate) fn export_dataset(
    state: State<'_, AppState>,
    instrument: String,
    period: String,
    format: String,
    from: Option<String>,
    to: Option<String>,
    path: Option<String>,
) -> Result<yixin_scope_app::ExportReport, String> {
    let from = parse_opt_date(from, "起始日期")?;
    let to = parse_opt_date(to, "结束日期")?;
    let path = path
        .filter(|p| !p.trim().is_empty())
        .map(std::path::PathBuf::from);
    state
        .data()
        .export_dataset(&instrument, &period, &format, from, to, path.as_deref())
        .map_err(err)
}

fn parse_opt_date(value: Option<String>, label: &str) -> Result<Option<chrono::NaiveDate>, String> {
    match value.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d")
            .map(Some)
            .map_err(|e| format!("{label}格式应为 YYYY-MM-DD: {e}")),
        None => Ok(None),
    }
}

#[tauri::command(async)]
pub(crate) fn generate_mock(
    app: AppHandle,
    state: State<'_, AppState>,
    instrument: String,
    period: String,
    bars: usize,
    start: Option<String>,
    seed: Option<u64>,
) -> Result<yixin_scope_app::DataResponse, String> {
    let start = match start.as_deref().filter(|s| !s.is_empty()) {
        Some(s) => Some(
            chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d")
                .map_err(|e| format!("起始日期格式应为 YYYY-MM-DD: {e}"))?,
        ),
        None => None,
    };
    let report = state
        .data()
        .generate_daily(&instrument, &period, bars, start, seed.unwrap_or(42))
        .map_err(err)?;
    broadcast(
        &app,
        &state,
        "generate",
        Some(report.dataset.clone()),
        Some(report.bars),
    );
    Ok(report)
}

#[tauri::command(async)]
pub(crate) fn import_csv(
    app: AppHandle,
    state: State<'_, AppState>,
    instrument: String,
    period: String,
    path: String,
) -> Result<yixin_scope_app::DataResponse, String> {
    let report = state
        .data()
        .import_csv(&instrument, &period, std::path::Path::new(&path))
        .map_err(err)?;
    broadcast(
        &app,
        &state,
        "import_csv",
        Some(report.dataset.clone()),
        Some(report.bars),
    );
    Ok(report)
}

#[tauri::command(async)]
pub(crate) fn import_history(
    app: AppHandle,
    state: State<'_, AppState>,
    instrument: String,
    period: String,
    source: String,
    start: Option<String>,
    end: Option<String>,
) -> Result<yixin_scope_app::DataResponse, String> {
    let parse_date = |s: &Option<String>| -> Result<Option<chrono::NaiveDate>, String> {
        match s.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
            Some(v) => chrono::NaiveDate::parse_from_str(v, "%Y-%m-%d")
                .map(Some)
                .map_err(|e| format!("日期格式应为 YYYY-MM-DD: {v}，{e}")),
            None => Ok(None),
        }
    };
    let start = parse_date(&start)?;
    let end = parse_date(&end)?;
    let report = state
        .data()
        .import_history(&instrument, &period, &source, start, end)
        .map_err(err)?;
    broadcast(
        &app,
        &state,
        "import_history",
        Some(report.dataset.clone()),
        Some(report.bars),
    );
    Ok(report)
}

#[tauri::command(async)]
pub(crate) fn update_from_sina(
    app: AppHandle,
    state: State<'_, AppState>,
    instrument: String,
    period: String,
) -> Result<yixin_scope_app::SinaUpdate, String> {
    let report = state
        .data()
        .update_from_sina(&instrument, &period)
        .map_err(err)?;
    broadcast(
        &app,
        &state,
        "update",
        Some(report.dataset.clone()),
        Some(report.added),
    );
    Ok(report)
}

#[tauri::command(async)]
pub(crate) fn list_contracts(
    state: State<'_, AppState>,
    exchange: String,
    product: String,
) -> Result<Vec<yixin_scope_app::ContractRow>, String> {
    state
        .data()
        .list_contracts(&exchange, &product)
        .map_err(err)
}
