//! 数据命令薄包装：实现位于 `yixin_desktop::commands::base::data`。

use tauri::async_runtime::spawn_blocking;
use tauri::{AppHandle, State};
use yixin_desktop::commands::base::data;

use crate::startup::Host;
use crate::state::AppState;

/// 当前数据修订号：前端启动时对齐，之后靠 `data-changed` 事件增量刷新。
#[tauri::command]
pub(crate) fn data_revision(state: State<'_, AppState>) -> u64 {
    data::data_revision(state.core())
}

/// 数据质量体检：重复时间戳、OHLC 非法、涨跌停越界、成交量为零、缺失交易日等。
#[tauri::command]
pub(crate) async fn validate_store_all(
    app: AppHandle,
    state: State<'_, AppState>,
    limit: Option<usize>,
) -> Result<yixin_scope_app::StoreQualityReport, String> {
    let host = Host(app);
    let service = state.data();
    let control = data::task_control(&host, "validate");
    let inner = control.clone();
    // 巡检可能扫描整个数据库，放到阻塞线程池，避免卡住 Tauri 主线程。
    let result = spawn_blocking(move || data::validate_store_all(&service, limit, &inner))
        .await
        .map_err(|e| format!("巡检线程异常: {e}"))?;
    data::finish_task(&control);
    result
}

/// 数据集就绪度预检：与回测/套利门禁同一口径。
#[tauri::command]
pub(crate) fn dataset_readiness(
    state: State<'_, AppState>,
    instrument: String,
    period: String,
    from: Option<String>,
    to: Option<String>,
) -> Result<yixin_scope_app::DatasetReadiness, String> {
    data::dataset_readiness(state.core(), instrument, period, from, to)
}

/// 实时 tick 采集概览：一个交易日、一个合约一行。
#[tauri::command]
pub(crate) fn tick_overview(
    state: State<'_, AppState>,
) -> Result<Vec<yixin_scope_app::TickDayInfo>, String> {
    data::tick_overview(state.core())
}

/// 数据管理页的列表：覆盖统计、缺口与占用空间一次返回。
#[tauri::command]
pub(crate) fn list_dataset_infos(
    state: State<'_, AppState>,
) -> Result<Vec<yixin_scope_app::DatasetDetail>, String> {
    data::list_dataset_infos(state.core())
}

#[tauri::command]
pub(crate) fn delete_dataset(
    app: AppHandle,
    state: State<'_, AppState>,
    instrument: String,
    period: String,
) -> Result<yixin_scope_app::DeleteReport, String> {
    data::delete_dataset(&Host(app), state.core(), instrument, period)
}

/// 按区间删除；`dry_run` 为 true 时只返回影响统计。
#[tauri::command]
pub(crate) fn delete_dataset_range(
    app: AppHandle,
    state: State<'_, AppState>,
    instrument: String,
    period: String,
    from: Option<String>,
    to: Option<String>,
    dry_run: Option<bool>,
) -> Result<yixin_scope_app::DeleteReport, String> {
    data::delete_dataset_range(&Host(app), state.core(), instrument, period, from, to, dry_run)
}

/// 清空行情数据库；`scope` 取 `all` / `bars` / `ticks`，`dry_run` 只返回影响统计。
///
/// tick 由实时行情线程落盘，运行中清空会不断重生：直接拒绝并提示先停行情。
#[tauri::command]
pub(crate) fn clear_all_data(
    app: AppHandle,
    state: State<'_, AppState>,
    scope: Option<String>,
    dry_run: Option<bool>,
) -> Result<yixin_scope_app::ClearReport, String> {
    data::clear_all_data(&Host(app), state.core(), scope, dry_run)
}

/// 导出数据集为 CSV / Parquet；`path` 缺省写入工作区 `output/export/`。
#[tauri::command]
pub(crate) fn export_dataset(
    state: State<'_, AppState>,
    instrument: String,
    period: String,
    format: String,
    from: Option<String>,
    to: Option<String>,
    path: Option<String>,
) -> Result<yixin_scope_app::ExportReport, String> {
    data::export_dataset(state.core(), instrument, period, format, from, to, path)
}

#[tauri::command]
pub(crate) async fn generate_mock(
    app: AppHandle,
    state: State<'_, AppState>,
    instrument: String,
    period: String,
    bars: usize,
    start: Option<String>,
    seed: Option<u64>,
) -> Result<yixin_scope_app::DataResponse, String> {
    let host = Host(app);
    let service = state.data();
    let control = data::task_control(&host, "generate");
    let inner = control.clone();
    let result = spawn_blocking(move || {
        data::generate_mock(&service, &inner, instrument, period, bars, start, seed)
    })
    .await
    .map_err(|e| format!("生成线程异常: {e}"))?;
    data::finish_task(&control);
    let report = result?;
    data::broadcast(
        &host,
        state.core(),
        "generate",
        Some(report.dataset.clone()),
        Some(report.bars),
    );
    Ok(report)
}

#[tauri::command]
pub(crate) async fn import_csv(
    app: AppHandle,
    state: State<'_, AppState>,
    instrument: String,
    period: String,
    path: String,
) -> Result<yixin_scope_app::DataResponse, String> {
    let host = Host(app);
    let service = state.data();
    let control = data::task_control(&host, "import_csv");
    let inner = control.clone();
    // CSV 解析与落盘是 CPU/IO 密集操作，放到阻塞线程池执行。
    let result = spawn_blocking(move || data::import_csv(&service, &inner, instrument, period, path))
        .await
        .map_err(|e| format!("导入线程异常: {e}"))?;
    data::finish_task(&control);
    let report = result?;
    data::broadcast(
        &host,
        state.core(),
        "import_csv",
        Some(report.dataset.clone()),
        Some(report.bars),
    );
    Ok(report)
}

/// 批量导入 CSV：每个文件可来自不同数据集，跨数据集并行、同数据集串行。
///
/// 单个文件失败只记录在返回明细里，不中断其余文件；返回汇总报告。
#[tauri::command]
pub(crate) async fn import_csv_batch(
    app: AppHandle,
    state: State<'_, AppState>,
    items: Vec<yixin_scope_app::dto::CsvImportItem>,
) -> Result<yixin_scope_app::dto::BatchImportReport, String> {
    let host = Host(app);
    let service = state.data();
    let control = data::task_control(&host, "import_csv_batch");
    let inner = control.clone();
    let result = spawn_blocking(move || data::import_csv_batch(&service, &inner, items))
        .await
        .map_err(|e| format!("批量导入线程异常: {e}"))?;
    data::finish_task(&control);
    let result = result?;
    // 有成功文件才广播数据变更，避免失败请求触发无意义刷新。
    if result.succeeded > 0 {
        data::broadcast(
            &host,
            state.core(),
            "import_csv_batch",
            None,
            Some(result.bars),
        );
    }
    Ok(result)
}

#[tauri::command]
pub(crate) async fn import_history(
    app: AppHandle,
    state: State<'_, AppState>,
    instrument: String,
    period: String,
    source: String,
    start: Option<String>,
    end: Option<String>,
) -> Result<yixin_scope_app::DataResponse, String> {
    let host = Host(app);
    let service = state.data();
    let control = data::task_control(&host, "import_history");
    let inner = control.clone();
    let result = spawn_blocking(move || {
        data::import_history(&service, &inner, instrument, period, source, start, end)
    })
    .await
    .map_err(|e| format!("在线导入线程异常: {e}"))?;
    data::finish_task(&control);
    let report = result?;
    data::broadcast(
        &host,
        state.core(),
        "import_history",
        Some(report.dataset.clone()),
        Some(report.bars),
    );
    Ok(report)
}

#[tauri::command]
pub(crate) async fn update_from_sina(
    app: AppHandle,
    state: State<'_, AppState>,
    instrument: String,
    period: String,
) -> Result<yixin_scope_app::SinaUpdate, String> {
    let host = Host(app);
    let service = state.data();
    let control = data::task_control(&host, "update");
    let inner = control.clone();
    let result = spawn_blocking(move || data::update_from_sina(&service, &inner, instrument, period))
        .await
        .map_err(|e| format!("更新线程异常: {e}"))?;
    data::finish_task(&control);
    let report = result?;
    data::broadcast(
        &host,
        state.core(),
        "update",
        Some(report.dataset.clone()),
        Some(report.added),
    );
    Ok(report)
}

/// 取消正在运行的数据后台任务。
#[tauri::command]
pub(crate) fn cancel_data_task() {
    data::cancel_data_task();
}

#[tauri::command]
pub(crate) fn list_contracts(
    state: State<'_, AppState>,
    exchange: String,
    product: String,
) -> Result<Vec<yixin_scope_app::ContractRow>, String> {
    data::list_contracts(state.core(), exchange, product)
}
