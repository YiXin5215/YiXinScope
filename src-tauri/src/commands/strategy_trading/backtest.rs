//! 回测与优化：参数运行与报告导出。

use tauri::State;
use yixin_desktop::commands::strategy_trading as st;
use yixin_scope_app::BacktestRequest;
#[cfg(feature = "strategy")]
use yixin_scope_app::OptimizeRequest;

use yixin_desktop::DesktopHost;

use crate::startup::Host;
use crate::state::AppState;

/// 执行回测。耗时任务放到阻塞线程池，窗口保持可交互；进度经 `backtest-progress`
/// 事件推送，每约 1% 一条。
#[tauri::command]
pub(crate) async fn run_backtest(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    req: BacktestRequest,
) -> Result<yixin_engine::BacktestResult, String> {
    let host = Host(app);
    let service = state.backtest();
    let cancel = state.backtest_cancel.clone();

    tauri::async_runtime::spawn_blocking(move || {
        st::run_backtest(&service, &cancel, &req, |progress| {
            host.emit_event("backtest-progress", progress);
        })
    })
    .await
    .map_err(|e| format!("回测任务异常结束: {e}"))?
}

/// 用编辑器里的内容临时回测（一键回测）：源码不落盘，语法错误原样回传。
#[cfg(feature = "strategy")]
#[tauri::command]
pub(crate) async fn run_backtest_source(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    req: BacktestRequest,
    source: String,
) -> Result<yixin_engine::BacktestResult, String> {
    let host = Host(app);
    let service = state.backtest();
    let cancel = state.backtest_cancel.clone();

    tauri::async_runtime::spawn_blocking(move || {
        st::run_backtest_source(&service, &cancel, &req, &source, |progress| {
            host.emit_event("backtest-progress", progress);
        })
    })
    .await
    .map_err(|e| format!("回测任务异常结束: {e}"))?
}

/// 请求中止正在运行的回测：引擎在下一个进度回调点返回取消。
#[tauri::command]
pub(crate) fn cancel_backtest(state: State<'_, AppState>) {
    st::cancel_backtest(state.core());
}

/// 参数优化：网格/随机/GA 并行扫描，同样放到阻塞线程池执行。
#[cfg(feature = "strategy")]
#[tauri::command]
pub(crate) async fn run_optimize(
    state: State<'_, AppState>,
    req: OptimizeRequest,
) -> Result<yixin_scope_app::OptimizeResponse, String> {
    let service = state.backtest();

    tauri::async_runtime::spawn_blocking(move || st::run_optimize(service, &req))
        .await
        .map_err(|e| format!("优化任务异常结束: {e}"))?
}

/// 导出回测 HTML 报告；`path` 为空时写入工作区 `output/`。
#[tauri::command]
pub(crate) async fn export_report(
    state: State<'_, AppState>,
    req: BacktestRequest,
    path: Option<String>,
) -> Result<String, String> {
    let service = state.backtest();
    tauri::async_runtime::spawn_blocking(move || st::export_report(service, &req, path))
        .await
        .map_err(|e| format!("报告导出异常结束: {e}"))?
}
