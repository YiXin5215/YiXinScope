//! 回测与优化：参数运行与报告导出。

use std::sync::atomic::Ordering;

use tauri::{Emitter, State};
use yixin_scope_app::BacktestRequest;
#[cfg(feature = "strategy")]
use yixin_scope_app::OptimizeRequest;
#[cfg(feature = "strategy")]
use yixin_scope_mod_strategy_trading::OptimizationService;

use crate::state::{err, AppState};

/// 执行回测。耗时任务放到阻塞线程池，窗口保持可交互；进度经 `backtest-progress`
/// 事件推送，每约 1% 一条。
#[tauri::command]
pub(crate) async fn run_backtest(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    req: BacktestRequest,
) -> Result<yixin_scope_engine::BacktestResult, String> {
    let service = state.backtest();
    let cancel = state.backtest_cancel.clone();
    cancel.store(false, Ordering::SeqCst);

    tauri::async_runtime::spawn_blocking(move || {
        let run = service.run_with_progress(&req, &mut |progress| {
            let _ = app.emit("backtest-progress", &progress);
            !cancel.load(Ordering::SeqCst)
        });
        run.map_err(err)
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
) -> Result<yixin_scope_engine::BacktestResult, String> {
    let service = state.backtest();
    let cancel = state.backtest_cancel.clone();
    cancel.store(false, Ordering::SeqCst);

    tauri::async_runtime::spawn_blocking(move || {
        let run = service.run_source(
            &req,
            &source,
            Some(&mut |progress| {
                let _ = app.emit("backtest-progress", &progress);
                !cancel.load(Ordering::SeqCst)
            }),
        );
        run.map_err(err)
    })
    .await
    .map_err(|e| format!("回测任务异常结束: {e}"))?
}

/// 请求中止正在运行的回测：引擎在下一个进度回调点返回取消。
#[tauri::command]
pub(crate) fn cancel_backtest(state: State<'_, AppState>) {
    state.backtest_cancel.store(true, Ordering::SeqCst);
}

/// 参数优化：网格/随机/GA 并行扫描，同样放到阻塞线程池执行。
#[cfg(feature = "strategy")]
#[tauri::command]
pub(crate) async fn run_optimize(
    state: State<'_, AppState>,
    req: OptimizeRequest,
) -> Result<yixin_scope_app::OptimizeResponse, String> {
    let service = OptimizationService::new(state.backtest());

    tauri::async_runtime::spawn_blocking(move || service.run(&req).map_err(err))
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
    let out = path
        .filter(|p| !p.trim().is_empty())
        .map(std::path::PathBuf::from);
    tauri::async_runtime::spawn_blocking(move || {
        service
            .export_report(&req, out)
            .map(|p| p.display().to_string())
            .map_err(err)
    })
    .await
    .map_err(|e| format!("报告导出异常结束: {e}"))?
}
