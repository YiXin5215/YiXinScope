//! 策略交易桌面端：共享壳 + 策略交易模块。

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::fs::File;
use std::sync::Arc;

use fs4::fs_std::FileExt;
use tauri::Manager;
use yixin_scope_app::modules::StrategyFactoryRegistry;
use yixin_scope_app::{AppPaths, Product};
use yixin_scope_desktop::AppState;

fn main() {
    // 单实例互斥必须早于读配置、连柜台：两个实例会同时写 data/ 并各登一份账户。
    let _instance = match lock_single_instance() {
        Ok(file) => file,
        Err(message) => fail_startup(&message),
    };

    let mut registry = StrategyFactoryRegistry::new();
    registry.install(yixin_scope_mod_strategy_trading::StrategyTradingModule);
    let state = AppState::new(Arc::new(registry));
    yixin_scope_desktop::init(&state);

    let app = tauri::Builder::default()
        .manage(state)
        .setup(|app| {
            let state = app.state::<AppState>();
            yixin_scope_desktop::setup(app.handle(), &state);
            Ok(())
        })
        .invoke_handler(yixin_scope_desktop::handler())
        .build(tauri::generate_context!())
        .expect("Tauri 启动失败");
    app.run(|handle, event| {
        if let tauri::RunEvent::Exit = event {
            yixin_scope_desktop::on_exit(handle);
        }
    });
}

/// 对数据根目录加跨进程独占锁，保证同一份数据只被一个桌面端实例使用。
///
/// 两个实例并发会互相覆盖 `data/`（OrderRef 计数、K 线落盘、持仓快照），
/// 还会各自向柜台登录同一账户。锁句柄必须活到进程退出（drop 即解锁），
/// 因此返回值要绑定在 `main` 的局部变量上。
fn lock_single_instance() -> Result<File, String> {
    let paths = AppPaths::discover_for_gui(Product::Scope);
    let lock_path = paths.root().join(".yixin.lock");
    let file = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|e| format!("打开单实例锁文件 {} 失败：{e}", lock_path.display()))?;
    file.try_lock_exclusive().map_err(|_| {
        format!(
            "另一个 YiXinScope 实例正在使用同一份数据目录（锁文件 {}），请先关闭已运行的实例。",
            lock_path.display()
        )
    })?;
    Ok(file)
}

/// 启动失败：打印并落一份日志后退出。
///
/// 发行版是 `windows_subsystem = "windows"`，没有控制台，`eprintln!` 看不到，
/// 所以同时写 `logs/startup-error.log` 供事后排查。
fn fail_startup(message: &str) -> ! {
    eprintln!("{message}");
    let paths = AppPaths::discover_for_gui(Product::Scope);
    let _ = std::fs::create_dir_all(paths.logs_dir());
    let _ = std::fs::write(
        paths.logs_dir().join("startup-error.log"),
        format!(
            "{} {message}\n",
            chrono::Local::now().format("%Y-%m-%d %H:%M:%S")
        ),
    );
    std::process::exit(1)
}
