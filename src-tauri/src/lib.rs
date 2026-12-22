//! YiXinScope 桌面壳：CTA 策略交易应用。
//!
//! 设计约定：
//! - 命令一律返回 `Result<_, String>`，前端按字符串展示错误；
//! - 状态里不缓存业务对象，每次请求按当前配置重建服务，避免「改了配置不生效」；
//! - 模拟盘在后台线程按固定节奏喂 bar，CTP 会话轮询交易回报与行情 tick，
//!   统一通过 `trading-snapshot` 事件推送快照。

mod commands;
mod export_bindings;
mod sink;
mod startup;
mod state;

use tauri::Manager;
use yixin_desktop::Brand;

pub use state::AppState;

/// 命令处理器：按应用壳启用的 Cargo 特性（`strategy` / `ctp`）装配命令。
pub fn handler() -> impl Fn(tauri::ipc::Invoke<tauri::Wry>) -> bool + Send + Sync + 'static {
    commands::handler()
}

/// 启动期的公共初始化：日志、panic 钩子与命令清单自检。
pub fn init(state: &AppState) {
    startup::init_tracing(state.paths());
    // 启动/退出与上次异常退出记录：报备要求运行事件可追溯。
    yixin_desktop::lifecycle::on_startup(state.paths(), state.product());
    // GUI 进程没有 stderr，panic 默认输出会静默丢失；挂上钩子写进日志文件。
    std::panic::set_hook(Box::new(|info| {
        tracing::error!(target: "panic", "{info}");
    }));
    #[cfg(debug_assertions)]
    {
        // 分组注册后靠命令名分发，重名会让其中一个处理器永远收不到请求。
        let mut names = commands::manifest();
        names.sort_unstable();
        if let Some(pair) = names.windows(2).find(|w| w[0] == w[1]) {
            panic!("命令名重复注册：{}", pair[0]);
        }
    }
    let brand = Brand::for_product(state.product());
    tracing::info!(
        product = brand.name,
        root = %state.paths().root().display(),
        "应用启动"
    );
    tracing::info!(commands = commands::manifest().len(), "命令注册完成");
}

/// Tauri setup 阶段的公共启动逻辑：清理旧周期、补齐行情、拉起定时任务。
pub fn setup(app: &tauri::AppHandle, state: &AppState) {
    // 会话线程从这里向事件总线推送快照/错误/状态；必须在启动任何会话之前装好。
    state
        .sink
        .set(std::sync::Arc::new(sink::EventSink::new(app.clone())));
    startup::on_setup(app, state);
}

/// 正常退出：写 `normal_exit` 生命周期事件并清理运行标记。
pub fn on_exit(app: &tauri::AppHandle) {
    let state = app.state::<AppState>();
    yixin_desktop::lifecycle::on_exit(state.paths());
}
