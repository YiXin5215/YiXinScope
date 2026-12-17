//! CTP 行情推送：网关订阅、tick/bar 事件转发与柜台账户列表。

use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::{AppHandle, Emitter, State};
use yixin_core::SpecSource;
use yixin_scope_gateway_ctp::{CtpMdConfig, GatewayError, MdGateway};

use crate::startup::flow_tag;
use crate::state::{append_live_bar, AppState};

#[derive(Serialize, Clone, ts_rs::TS)]
pub(crate) struct MdTick {
    instrument: String,
    dt: String,
    last: f64,
    open: f64,
    high: f64,
    low: f64,
    pre_close: f64,
    change: f64,
    change_pct: f64,
    volume: i64,
    open_interest: i64,
    bid1: Option<f64>,
    ask1: Option<f64>,
    limit_up: Option<f64>,
    limit_down: Option<f64>,
    bids: Vec<PriceLevel>,
    asks: Vec<PriceLevel>,
    /// 行情延迟（毫秒）：本地接收时刻 − tick 时间戳；时钟不可比时为 None。
    latency_ms: Option<i64>,
    /// 距上一条 tick 的间隔（毫秒），用于看「数据还在来但已经变慢」。
    tick_gap_ms: Option<i64>,
}

#[derive(Serialize, Clone, ts_rs::TS)]
pub(crate) struct PriceLevel {
    price: f64,
    volume: i64,
}

/// 由 tick 合成的一根 1 分钟 K 线。
#[derive(Serialize, Clone, ts_rs::TS)]
pub(crate) struct MdBar {
    instrument: String,
    dt: String,
    open: f64,
    high: f64,
    low: f64,
    close: f64,
    volume: i64,
    open_interest: i64,
}

fn md_bar_payload(bar: &yixin_core::Bar, tick_size: f64) -> MdBar {
    MdBar {
        instrument: bar.instrument.to_string(),
        dt: bar.dt.format("%Y-%m-%d %H:%M").to_string(),
        open: bar.open.to_f64(tick_size),
        high: bar.high.to_f64(tick_size),
        low: bar.low.to_f64(tick_size),
        close: bar.close.to_f64(tick_size),
        volume: bar.volume,
        open_interest: bar.open_interest,
    }
}

#[derive(Serialize, Clone, ts_rs::TS)]
pub(crate) struct MdStatus {
    running: bool,
    message: String,
    /// 最近一条 tick 的延迟/断流指标，网关刚启动时为 None。
    latency_ms: Option<i64>,
    last_tick_ts: Option<String>,
    tick_age_secs: Option<i64>,
    /// 交易时段内超过阈值无 tick（与交易会话的断流熔断同一口径）。
    stale: bool,
}

impl MdStatus {
    /// 只带运行状态与文案（订阅/退订等瞬时提示）。
    fn simple(running: bool, message: impl Into<String>) -> Self {
        MdStatus {
            running,
            message: message.into(),
            latency_ms: None,
            last_tick_ts: None,
            tick_age_secs: None,
            stale: false,
        }
    }
}

#[derive(Serialize, ts_rs::TS)]
pub(crate) struct AccountInfo {
    name: String,
    md_front: Vec<String>,
    td_front: Vec<String>,
    enabled: bool,
}

/// 行情/交易可选的柜台环境预设（来自 config/app.toml 的 [[accounts]]）。
#[tauri::command]
pub(crate) fn list_accounts(state: State<'_, AppState>) -> Vec<AccountInfo> {
    state
        .config()
        .accounts
        .iter()
        .map(|a| AccountInfo {
            name: a.name.clone(),
            md_front: a.md_front_addrs(),
            td_front: a.td_front_addrs(),
            enabled: a.enabled,
        })
        .collect()
}

/// 订阅 CTP 行情：启动网关后把 tick 以 `md-tick` 事件推给前端（约 10 条/秒）。
#[tauri::command]
pub(crate) fn md_start(
    app: AppHandle,
    state: State<'_, AppState>,
    instrument: String,
    account: Option<String>,
) -> Result<(), String> {
    start_md_gateway(app, state.inner(), instrument, account)
}

/// 行情网关是否已在推送（订阅表存在于 `AppState::md`）。
fn md_running(state: &AppState) -> bool {
    state.md.lock().map(|g| g.is_some()).unwrap_or(false)
}

/// 启动行情网关并把首个合约写进订阅表。
///
/// `md_subscribe` 与 `md_start` 共用：首次订阅一条腿时走这里，后续腿走动态追加。
fn start_md_gateway(
    app: AppHandle,
    state: &AppState,
    instrument: String,
    account: Option<String>,
) -> Result<(), String> {
    let id: yixin_core::InstrumentId = instrument
        .parse()
        .map_err(|e| format!("合约非法 {instrument}: {e}"))?;
    if id.is_continuous() {
        return Err(format!(
            "{id} 是主力连续代码，CTP 订阅需要具体合约（如 SHFE.rb2601）"
        ));
    }
    let config = state.config();
    let acc = config
        .accounts
        .iter()
        .find(|a| a.enabled && account.as_deref().is_none_or(|n| a.name == n))
        .ok_or_else(|| {
            "config/app.toml 没有启用的 CTP 账户：取消注释 [[accounts]] 并填写账号".to_string()
        })?;
    let md_cfg = CtpMdConfig {
        front_addrs: acc.md_front_addrs(),
        broker_id: acc.broker_id.clone(),
        user_id: acc.user_id.clone(),
        password: acc.effective_password(),
        // 行情流同样按账户分目录：不同账户共用一个流目录会让 CTP 重放旧流，
        // 登录与订阅变慢。
        flow_path: state
            .paths
            .flow_dir()
            .join("md")
            .join(flow_tag(&acc.name))
            .to_string_lossy()
            .into_owned(),
        production_mode: acc.production_mode,
        instruments: vec![id.clone()],
        // 只有生产（真实）行情源才过滤重放的旧 tick；SimNow 等评测/7×24 环境
        // 按虚拟时钟回放（ActionDay 落后真实日期），过滤会把整路行情丢光。
        drop_stale_ticks: acc.production_mode,
    };
    let (gateway, rx) = MdGateway::new(md_cfg, state.specs(), state.calendar());
    {
        let mut guard = state.md.lock().map_err(|_| "行情状态损坏".to_string())?;
        if guard.is_some() {
            return Err("行情正在推送，请先停止".into());
        }
        gateway.start().map_err(|e| match e {
            GatewayError::FeatureDisabled => {
                "当前构建未启用 ctp：请用 npm run build -- --no-bundle --features ctp 重新编译"
                    .to_string()
            }
            other => other.to_string(),
        })?;
        *guard = Some(gateway);
    }

    state.md_stop.store(false, Ordering::SeqCst);
    let stop = state.md_stop.clone();
    let status_symbol = id.to_string();
    let specs = state.specs();
    let store = state.data().store();
    // tick 落盘与 1m 合成并行：tick 攒批写 data/ticks，bar 写 data/bars。
    // 7×24 仿真环境的行情按虚拟时钟推进，落盘会把非交易时段的仿真数据写进
    // 历史文件，因此这类账户只推前端、不落盘。
    let record_market_data = acc.record_market_data;
    if !record_market_data {
        tracing::info!(account = %acc.name, "该行情源不落盘：tick 与 1m K 线只推前端");
    }
    let record_ticks = state.config().record_ticks && record_market_data;
    let hub = state.hub.clone();
    let app_for_thread = app.clone();
    let counters = state.counters.clone();
    let last_tick_shared = state.last_tick_at.clone();
    let status_inst = id.clone();
    let thread_symbol = status_symbol.clone();
    std::thread::spawn(move || {
        let mut builders: std::collections::BTreeMap<
            yixin_core::InstrumentId,
            yixin_data::BarBuilder,
        > = std::collections::BTreeMap::new();
        // 按合约限流：全局限流会让多合约互相挤掉，行情快时部分自选几分钟不刷新。
        let mut last_emit: HashMap<String, std::time::Instant> = HashMap::new();
        let mut tick_days: std::collections::BTreeSet<chrono::NaiveDate> =
            std::collections::BTreeSet::new();
        // 实时 bar 落盘后通知各页刷新；CTP 秒级推送，按分钟级节流广播。
        let mut last_announce = Instant::now();
        let mut dirty = false;
        // 行情延迟/断流指标：last_tick_at 用于判秒级断流，latency 用于看时钟差。
        let mut last_tick_at: Option<Instant> = None;
        let mut prev_tick_at: Option<Instant> = None;
        let mut last_latency: Option<i64> = None;
        let mut last_tick_ts: Option<String> = None;
        let mut last_status = Instant::now();
        loop {
            if stop.load(Ordering::SeqCst) {
                break;
            }
            match rx.recv_timeout(Duration::from_millis(200)) {
                Ok(t) => {
                    // 延迟 = 本地接收时刻 − tick 时间戳；与本地时钟差过大的源
                    // （如 7×24 仿真虚拟时钟）不给出误导性数字。
                    let recv = chrono::Local::now().naive_local();
                    counters.inc_md_ticks();
                    if let Ok(mut guard) = last_tick_shared.lock() {
                        *guard = Some(recv);
                    }
                    let lat = (recv - t.dt).num_milliseconds();
                    last_latency = if (-5_000..=60_000).contains(&lat) {
                        Some(lat.max(0))
                    } else {
                        None
                    };
                    last_tick_ts = Some(t.dt.format("%Y-%m-%d %H:%M:%S").to_string());
                    let gap_ms = prev_tick_at.map(|p| p.elapsed().as_millis() as i64);
                    prev_tick_at = Some(Instant::now());
                    last_tick_at = prev_tick_at;
                    if record_ticks {
                        hub.record_tick(t.clone());
                        tick_days.insert(t.trading_day);
                    }
                    // 每条 tick 都参与 1 分钟 K 线合成，不受前端刷新节流影响。
                    let builder = builders.entry(t.instrument.clone()).or_default();
                    if let Some(bar) = builder.on_tick(&t) {
                        if record_market_data {
                            append_live_bar(&store, &bar);
                            dirty = true;
                        }
                    }
                    // CTP 一秒可能几百笔，前端每个合约只按 10 条/秒刷新。
                    let now = std::time::Instant::now();
                    let key = t.instrument.to_string();
                    if last_emit
                        .get(&key)
                        .is_some_and(|p| now.duration_since(*p) < Duration::from_millis(100))
                    {
                        continue;
                    }
                    last_emit.insert(key, now);
                    let tick_size = specs.tick_size(&t.instrument);
                    let last = t.last.to_f64(tick_size);
                    let pre = t.pre_close.to_f64(tick_size);
                    let change = last - pre;
                    let payload = MdTick {
                        instrument: t.instrument.to_string(),
                        dt: t.dt.format("%H:%M:%S").to_string(),
                        last,
                        open: t.open.to_f64(tick_size),
                        high: t.high.to_f64(tick_size),
                        low: t.low.to_f64(tick_size),
                        pre_close: pre,
                        change,
                        change_pct: if pre != 0.0 {
                            change / pre * 100.0
                        } else {
                            0.0
                        },
                        volume: t.volume,
                        open_interest: t.open_interest,
                        bid1: t.bid1.map(|p| p.to_f64(tick_size)),
                        ask1: t.ask1.map(|p| p.to_f64(tick_size)),
                        limit_up: t.limit_up.map(|p| p.to_f64(tick_size)),
                        limit_down: t.limit_down.map(|p| p.to_f64(tick_size)),
                        bids: t
                            .bids
                            .iter()
                            .map(|l| PriceLevel {
                                price: l.price.to_f64(tick_size),
                                volume: l.volume,
                            })
                            .collect(),
                        asks: t
                            .asks
                            .iter()
                            .map(|l| PriceLevel {
                                price: l.price.to_f64(tick_size),
                                volume: l.volume,
                            })
                            .collect(),
                        latency_ms: last_latency,
                        tick_gap_ms: gap_ms,
                    };
                    let _ = app_for_thread.emit("md-tick", &payload);
                    if let Some(bar) = builders.get(&t.instrument).and_then(|b| b.current()) {
                        let _ = app_for_thread.emit("md-bar", md_bar_payload(bar, tick_size));
                    }
                }
                Err(crossbeam_timeout) => {
                    if crossbeam_timeout.is_disconnected() {
                        break;
                    }
                }
            }
            if record_ticks {
                hub.flush_ticks();
            }
            // 每秒推送一次健康度：延迟、距上一条 tick 的秒数、交易时段内是否断流。
            if last_status.elapsed() >= Duration::from_secs(1) {
                last_status = Instant::now();
                let age = last_tick_at.map(|t| t.elapsed().as_secs() as i64);
                let in_session = specs
                    .spec(&status_inst)
                    .map(|s| s.is_in_session(chrono::Local::now().time()))
                    .unwrap_or(false);
                let stale = in_session && age.is_some_and(|a| a >= 15);
                let _ = app_for_thread.emit(
                    "md-status",
                    MdStatus {
                        running: true,
                        message: format!("已订阅 {thread_symbol}"),
                        latency_ms: last_latency,
                        last_tick_ts: last_tick_ts.clone(),
                        tick_age_secs: age,
                        stale,
                    },
                );
            }
            if dirty && last_announce.elapsed() >= Duration::from_secs(60) {
                last_announce = Instant::now();
                dirty = false;
                crate::commands::announce(&app_for_thread, hub.bump_revision(), "live", None, None);
            }
        }
        // 停止时把未完成的一分钟也落盘，避免丢弃当前分钟已产生的成交。
        if record_market_data {
            for builder in builders.values() {
                if let Some(bar) = builder.current() {
                    append_live_bar(&store, bar);
                    dirty = true;
                }
            }
        }
        if record_ticks {
            let days: Vec<chrono::NaiveDate> = tick_days.into_iter().collect();
            hub.finish_ticks(&days);
        }
        if dirty {
            crate::commands::announce(&app_for_thread, hub.bump_revision(), "live", None, None);
        }
        let _ = app_for_thread.emit("md-status", MdStatus::simple(false, "行情推送已停止"));
    });

    let _ = app.emit(
        "md-status",
        MdStatus::simple(
            true,
            if record_market_data {
                format!("已订阅 {status_symbol}")
            } else {
                format!("已订阅 {status_symbol}（该源不落盘）")
            },
        ),
    );
    Ok(())
}

#[tauri::command]
pub(crate) fn md_stop(state: State<'_, AppState>) -> Result<(), String> {
    state.md_stop.store(true, Ordering::SeqCst);
    let taken = state
        .md
        .lock()
        .map_err(|_| "行情状态损坏".to_string())?
        .take();
    if let Some(gw) = taken {
        gw.stop();
    }
    Ok(())
}

/// 自选合约订阅：网关未启动时用当前行情环境启动，已启动则动态追加。
#[tauri::command]
pub(crate) fn md_subscribe(
    app: AppHandle,
    state: State<'_, AppState>,
    instrument: String,
    account: Option<String>,
) -> Result<(), String> {
    let id: yixin_core::InstrumentId = instrument
        .trim()
        .parse()
        .map_err(|e| format!("合约非法 {instrument}: {e}"))?;
    if id.is_continuous() {
        return Err(format!(
            "{id} 是主力连续代码，CTP 订阅需要具体合约（如 SHFE.rb2601）"
        ));
    }
    let running = state
        .md
        .lock()
        .map_err(|_| "行情状态损坏".to_string())?
        .is_some();
    if !running {
        match start_md_gateway(app.clone(), state.inner(), instrument, account) {
            // 网关按该合约启动，首个合约已在订阅表里。
            Ok(()) => return Ok(()),
            // 并发首次订阅的竞态：另一个请求先一步拉起了网关，这里退化为动态追加。
            // 不这样兜底的话，失败的调用方会以为该合约已订阅，某条腿会永久没有行情。
            Err(_) if md_running(state.inner()) => {}
            Err(e) => return Err(e),
        }
    }
    {
        let guard = state.md.lock().map_err(|_| "行情状态损坏".to_string())?;
        let gw = guard.as_ref().ok_or("行情状态损坏")?;
        gw.subscribe(std::slice::from_ref(&id))
            .map_err(|e| e.to_string())?;
    }
    let _ = app.emit("md-status", MdStatus::simple(true, format!("已订阅 {id}")));
    Ok(())
}

/// 取消自选订阅；订阅清空时顺带停止网关。
#[tauri::command]
pub(crate) fn md_unsubscribe(
    app: AppHandle,
    state: State<'_, AppState>,
    instrument: String,
) -> Result<(), String> {
    let id: yixin_core::InstrumentId = instrument
        .trim()
        .parse()
        .map_err(|e| format!("合约非法 {instrument}: {e}"))?;
    let empty = {
        let guard = state.md.lock().map_err(|_| "行情状态损坏".to_string())?;
        match guard.as_ref() {
            Some(gw) => gw
                .unsubscribe(std::slice::from_ref(&id))
                .map_err(|e| e.to_string())?,
            None => return Ok(()),
        }
    };
    if empty {
        state.md_stop.store(true, Ordering::SeqCst);
        let taken = state
            .md
            .lock()
            .map_err(|_| "行情状态损坏".to_string())?
            .take();
        if let Some(gw) = taken {
            gw.stop();
        }
        let _ = app.emit(
            "md-status",
            MdStatus::simple(false, "自选已清空，行情推送已停止"),
        );
    } else {
        let _ = app.emit("md-status", MdStatus::simple(true, format!("已取消 {id}")));
    }
    Ok(())
}
