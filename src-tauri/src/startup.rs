//! 启动流程：CTP 流目录命名、合约表后台刷新、行情自动补齐双触发与日志初始化。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use chrono::{Local, NaiveTime};
use tauri::Manager;
use yixin_scope_app::AppPaths;
use yixin_data::{ContractRow, InstrumentSpecs};
use yixin_scope_gateway_ctp::CtpTdConfig;
use yixin_scope_mod_strategy_trading::fetch_ctp_instruments;

use crate::commands::announce;
use crate::state::AppState;

pub(crate) use yixin_scope_app::flow_tag;

/// 启动时在后台拉取 CTP 合约表，成功后重建 `config/instruments.toml` 并热替换内存规格。
///
/// 失败只记日志，不阻塞界面启动。
pub(crate) fn spawn_ctp_instrument_refresh(state: &AppState) {
    let config = state.config();
    let hub = state.hub.clone();
    let paths = state.paths.clone();
    std::thread::spawn(move || {
        if !cfg!(feature = "ctp") {
            tracing::info!("当前构建未启用 ctp，跳过启动时获取合约表");
            return;
        }
        for acc in config.accounts.iter().filter(|a| a.enabled) {
            let front_addrs = acc.td_front_addrs();
            if front_addrs.is_empty() {
                continue;
            }
            let cfg = CtpTdConfig {
                front_addrs,
                broker_id: acc.broker_id.clone(),
                user_id: acc.user_id.clone(),
                password: acc.effective_password(),
                app_id: acc.app_id.clone(),
                auth_code: acc.auth_code.clone(),
                product_info: acc.effective_product_info(),
                investor_id: acc.investor_id.clone(),
                flow_path: paths
                    .flow_dir()
                    .join("td_instruments")
                    .join(flow_tag(&acc.name))
                    .to_string_lossy()
                    .into_owned(),
                production_mode: acc.production_mode,
                order_ref_file: paths.orders_dir().join("order_ref.json"),
            };
            tracing::info!(account = %acc.name, "启动时拉取 CTP 合约表");
            let current = hub.specs();
            match fetch_ctp_instruments(cfg, current, Duration::from_secs(20)) {
                Ok(list) if !list.is_empty() => {
                    let rows: Vec<ContractRow> = list
                        .iter()
                        .map(|i| ContractRow {
                            id: i.instrument.clone(),
                            tick_size: i.tick_size,
                            multiplier: i.multiplier,
                            option: i.option.clone(),
                        })
                        .collect();
                    let path = paths.config_file("instruments.toml");
                    match InstrumentSpecs::save_contracts(&path, &rows) {
                        Ok(n) => {
                            if let Ok(reloaded) = InstrumentSpecs::load_or_builtin(&path) {
                                hub.replace_specs(Arc::new(reloaded));
                            }
                            tracing::info!(account = %acc.name, contracts = n, "CTP 合约表已刷新");
                        }
                        Err(e) => tracing::error!(error = %e, "保存合约表失败"),
                    }
                    return;
                }
                Ok(_) => tracing::warn!(account = %acc.name, "CTP 合约表为空"),
                Err(e) => tracing::warn!(account = %acc.name, error = %e, "拉取合约表失败"),
            }
        }
        tracing::warn!("没有可用的 CTP 账户，跳过启动时获取合约表");
    });
}

// ---------------------------------------------------------------------------
// 行情自动补齐：启动触发 + 交易日收盘定时触发，共用同一补齐入口。
// ---------------------------------------------------------------------------

/// 补齐进行中标志：防止启动触发与定时触发（或配置保存引发的连续触发）并发跑两轮。
static REFRESH_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

/// 持有期间标记刷新进行中；drop 自动释放，panic 也不会卡死标志。
struct RefreshGuard;

impl Drop for RefreshGuard {
    fn drop(&mut self) {
        REFRESH_IN_FLIGHT.store(false, Ordering::SeqCst);
    }
}

/// 尝试占用刷新位；已被占用返回 None。
fn try_begin_refresh() -> Option<RefreshGuard> {
    REFRESH_IN_FLIGHT
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .ok()
        .map(|_| RefreshGuard)
}

/// 统一补齐入口：扫描全部已落盘的 1m/1d 数据集，逐个用新浪做尾部追加更新。
///
/// 「尾部追加」语义由 [`yixin_scope_app::DataService::update_from_sina`] 保证：
/// 早于已有最后一根的 bar 全部丢弃，不覆盖历史；同一轮内每个数据集之间
/// 留出间隔，避免触发新浪限频。每补到一个数据集就广播 `data-changed`，
/// 前端据此增量刷新。
fn run_market_data_refresh(app: &tauri::AppHandle) {
    let _guard = match try_begin_refresh() {
        Some(g) => g,
        None => {
            tracing::info!("数据自动补齐已在进行中，跳过本次触发");
            return;
        }
    };
    let state = app.state::<AppState>();
    let datasets = match state.data().datasets() {
        Ok(list) => list,
        Err(e) => {
            tracing::warn!(error = %e, "扫描数据集失败，跳过自动补齐");
            return;
        }
    };
    // 仅补齐落盘周期；派生周期（5m/1h/周/月等）读取时实时合成，无需落盘更新。
    let targets: Vec<(String, String)> = datasets
        .into_iter()
        .filter_map(|ds| {
            let (inst, period) = ds.split_once('/')?;
            (matches!(period, "1m" | "1d")).then(|| (inst.to_string(), period.to_string()))
        })
        .collect();
    if targets.is_empty() {
        tracing::info!("没有已落盘的数据集，跳过自动补齐");
        return;
    }
    tracing::info!(count = targets.len(), "开始自动补齐行情数据");
    let mut total_added = 0;
    for (inst, period) in targets {
        match state.data().update_from_sina(&inst, &period) {
            Ok(u) => {
                total_added += u.added;
                if let Some(w) = &u.warning {
                    tracing::warn!(dataset = %u.dataset, warning = %w, "自动补齐提示");
                }
                if u.added > 0 {
                    announce(
                        app,
                        state.hub.bump_revision(),
                        "update",
                        Some(u.dataset.clone()),
                        Some(u.added),
                    );
                    tracing::info!(dataset = %u.dataset, added = u.added, "自动补齐完成");
                }
            }
            Err(e) => {
                tracing::warn!(instrument = %inst, period = %period, error = %e, "自动补齐失败")
            }
        }
        std::thread::sleep(Duration::from_millis(400));
    }
    tracing::info!(added = total_added, "自动补齐行情数据结束");
}

/// 启动触发：进程起来后后台补齐一次，失败只记日志，不阻塞界面。
/// Tauri setup 阶段的公共启动逻辑，两个应用壳共用。
pub fn on_setup(app: &tauri::AppHandle, state: &AppState) {
    // 仅 1m/1d 落盘：启动时清掉历史遗留的派生周期目录，释放存储空间。
    match state.data().cleanup_legacy_periods() {
        Ok(removed) if !removed.is_empty() => {
            tracing::info!(?removed, "已清理历史派生周期数据");
        }
        Ok(_) => {}
        Err(e) => tracing::warn!("清理历史派生周期数据失败: {e}"),
    }
    spawn_ctp_instrument_refresh(state);
    // 行情自动补齐双触发：启动补齐一次 + 每个交易日收盘后定时补齐。
    spawn_market_data_refresh(app);
    spawn_market_data_scheduler(app);
}

pub(crate) fn spawn_market_data_refresh(handle: &tauri::AppHandle) {
    let app = handle.clone();
    std::thread::spawn(move || {
        let enabled = app.state::<AppState>().config().auto_fetch_on_start;
        if !enabled {
            tracing::info!("auto_fetch_on_start 已关闭，跳过启动自动补齐");
            return;
        }
        run_market_data_refresh(&app);
    });
}

/// 定时触发：每个交易日收盘后在配置时刻（`auto_fetch_time`，默认 15:35）补齐一次。
///
/// 线程常驻循环：每次醒来重新读配置与日历，计算下一个「交易日 + 配置时刻」，
/// 休眠到点后先复核（配置可能已改、时钟可能有变）再执行补齐。
/// `auto_fetch_time` 留空或非法时线程直接退出，需重启进程才能重新启用。
pub(crate) fn spawn_market_data_scheduler(handle: &tauri::AppHandle) {
    let app = handle.clone();
    std::thread::spawn(move || loop {
        let (time, calendar) = {
            let state = app.state::<AppState>();
            (state.config().auto_fetch_time.clone(), state.calendar())
        };
        let at = match NaiveTime::parse_from_str(time.trim(), "%H:%M") {
            Ok(t) => t,
            Err(_) => {
                if time.trim().is_empty() {
                    tracing::debug!("未配置 auto_fetch_time，收盘自动补齐关闭");
                } else {
                    tracing::warn!(time = %time, "auto_fetch_time 应为 HH:MM，收盘自动补齐关闭");
                }
                return;
            }
        };
        // 下一个触发点：今天已过时刻或今天非交易日，顺延到下一交易日同时刻。
        let now = Local::now().naive_local();
        let mut day = now.date();
        let mut target = day.and_time(at);
        if target <= now || !calendar.is_trading_day(day) {
            day = calendar.next_trading_day(day);
            target = day.and_time(at);
        }
        tracing::info!(
            next = %target.format("%Y-%m-%d %H:%M"),
            "下一次收盘自动补齐时间"
        );
        // 一次长睡在系统休眠/时钟跳变后会漂移，改为小步睡到目标时刻。
        loop {
            let now = Local::now().naive_local();
            if now >= target {
                break;
            }
            let remain = (target - now).to_std().unwrap_or(Duration::ZERO);
            std::thread::sleep(remain.min(Duration::from_secs(30)));
        }
        // 醒来后复核：配置可能已改为关闭，时钟可能有变。
        let (still_scheduled, calendar) = {
            let state = app.state::<AppState>();
            (
                NaiveTime::parse_from_str(state.config().auto_fetch_time.trim(), "%H:%M").is_ok(),
                state.calendar(),
            )
        };
        if !still_scheduled {
            tracing::info!("auto_fetch_time 已被清空，收盘自动补齐关闭");
            return;
        }
        if calendar.is_trading_day(Local::now().date_naive()) {
            run_market_data_refresh(&app);
        } else {
            tracing::info!("今日非交易日，跳过收盘自动补齐");
        }
    });
}

pub fn init_tracing(paths: &AppPaths) {
    use tracing_subscriber::EnvFilter;
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info,yixin_scope_desktop=debug,yixin_scope_app=debug"));
    let writer = tracing_appender::rolling::daily(paths.logs_dir(), "yixin-scope.log");
    let (writer, guard) = tracing_appender::non_blocking(writer);
    // 日志守卫需要活到进程结束；桌面端没有优雅退出点，直接泄漏最简单。
    Box::leak(Box::new(guard));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(writer)
        .try_init();
}
