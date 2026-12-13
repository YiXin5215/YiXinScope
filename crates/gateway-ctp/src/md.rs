//! CTP 行情网关（MdApi）。
//!
//! 未启用 `ctp` feature 时，[`MdGateway::start`] 直接返回
//! [`GatewayError::FeatureDisabled`]；启用后由 C++ bridge 驱动真实行情。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use chrono::NaiveDate;
use crossbeam_channel::{Receiver, Sender, bounded};
use yixin_core::{InstrumentId, SpecSource, Tick, TradingCalendar};

use crate::error::{GatewayError, GatewayResult};

/// CTP 行情接入配置。
#[derive(Debug, Clone)]
pub struct CtpMdConfig {
    /// 行情前置，如 `tcp://180.168.146.187:10211`（可多个）。
    pub front_addrs: Vec<String>,
    pub broker_id: String,
    pub user_id: String,
    pub password: String,
    /// 流文件目录（需可写）。
    pub flow_path: String,
    /// true=生产版本 API，false=测评版本。
    pub production_mode: bool,
    /// 需要订阅的合约。
    pub instruments: Vec<InstrumentId>,
    /// 丢弃明显过旧（登录时被重放）的行情。
    ///
    /// 真实行情源的 tick 延迟在秒级，超过 [`STALE_TICK_SECS`] 必然是流文件
    /// 重放的历史数据；7×24 仿真源按虚拟时钟推进，必须置 false。
    pub drop_stale_ticks: bool,
}

impl Default for CtpMdConfig {
    fn default() -> Self {
        CtpMdConfig {
            front_addrs: Vec::new(),
            broker_id: String::new(),
            user_id: String::new(),
            password: String::new(),
            flow_path: "./flow/md".into(),
            production_mode: false,
            instruments: Vec::new(),
            drop_stale_ticks: true,
        }
    }
}

/// 行情通道容量：约合数秒的高频 tick 量，消费端短暂卡顿不丢行情。
const TICK_CHANNEL_CAPACITY: usize = 8_192;

/// 重放行情判定阈值：真实行情源的 tick 延迟在秒级，超过这个时长的只可能是
/// 登录时从流文件里重放出来的历史行情。
#[cfg(feature = "ctp")]
const STALE_TICK_SECS: i64 = 300;

/// 行情网关：把 CTP 回调转成 [`Tick`] 事件流。
pub struct MdGateway {
    config: CtpMdConfig,
    specs: Arc<dyn SpecSource>,
    calendar: TradingCalendar,
    tx: Sender<Tick>,
    started: AtomicBool,
    #[cfg(feature = "ctp")]
    handle: std::sync::Mutex<Option<MdHandle>>,
}

impl MdGateway {
    /// 创建网关并返回行情接收端。
    ///
    /// 通道有界：消费端卡住时给 CTP 回调线程反压，而不是无限堆积内存。
    pub fn new(
        config: CtpMdConfig,
        specs: Arc<dyn SpecSource>,
        calendar: TradingCalendar,
    ) -> (Self, Receiver<Tick>) {
        let (tx, rx) = bounded(TICK_CHANNEL_CAPACITY);
        (
            MdGateway {
                config,
                specs,
                calendar,
                tx,
                started: AtomicBool::new(false),
                #[cfg(feature = "ctp")]
                handle: std::sync::Mutex::new(None),
            },
            rx,
        )
    }

    pub fn config(&self) -> &CtpMdConfig {
        &self.config
    }

    pub fn specs(&self) -> &Arc<dyn SpecSource> {
        &self.specs
    }

    pub fn calendar(&self) -> &TradingCalendar {
        &self.calendar
    }

    pub fn is_started(&self) -> bool {
        self.started.load(Ordering::SeqCst)
    }

    /// 启动行情：校验配置 → 创建 API → 注册前置 → `Init()`。
    #[cfg(feature = "ctp")]
    pub fn start(&self) -> GatewayResult<()> {
        if self.started.swap(true, Ordering::SeqCst) {
            return Err(GatewayError::Config("CTP 行情网关已经启动".into()));
        }
        let fail = |e: GatewayError| {
            self.started.store(false, Ordering::SeqCst);
            e
        };
        if self.config.front_addrs.is_empty() {
            return Err(fail(GatewayError::Config("缺少行情前置地址".into())));
        }
        if self.config.instruments.is_empty() {
            return Err(fail(GatewayError::Config("没有需要订阅的合约".into())));
        }
        // 旧流会在登录时被 SDK 重放：几天前的行情灌进当前会话，界面价格与
        // 成交量来回跳。先归档旧目录再建空目录；归档失败不阻塞连接。
        crate::flow::rotate(&self.config.flow_path).map_err(|e| {
            fail(GatewayError::Config(format!(
                "无法创建流目录 {}: {e}",
                self.config.flow_path
            )))
        })?;

        let flow = to_cstring(&self.config.flow_path)
            .map_err(|e| fail(GatewayError::Config(e.to_string())))?;
        let fronts = self
            .config
            .front_addrs
            .iter()
            .map(|f| to_cstring(f))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| fail(GatewayError::Config(e.to_string())))?;

        // SAFETY: flow 在调用期间存活，CTP 内部会拷贝路径。
        let client = unsafe {
            ffi_md::ctp_md_create(flow.as_ptr(), 0, 0, self.config.production_mode as i32)
        };
        if client.is_null() {
            return Err(fail(GatewayError::Config(
                "CreateFtdcMdApi 返回空指针（检查 SDK 是否链接成功）".into(),
            )));
        }

        let ctx = Arc::new(MdCtx {
            cfg: self.config.clone(),
            tx: self.tx.clone(),
            specs: self.specs.clone(),
            calendar: self.calendar.clone(),
            desired: std::sync::Mutex::new(self.config.instruments.clone()),
            logged_in: AtomicBool::new(false),
        });

        let cbs = ffi_md::CtpMdCallbacks {
            on_connected: Some(on_connected),
            on_disconnected: Some(on_disconnected),
            on_heartbeat_warning: Some(on_heartbeat_warning),
            on_login: Some(on_login),
            on_tick: Some(on_tick),
            on_sub_result: Some(on_sub_result),
            on_error: Some(on_error),
        };

        // SAFETY: client 非空；ctx 由 handle 里的 Arc 保活；fronts 由 bridge 自留副本。
        unsafe {
            ffi_md::ctp_md_set_callbacks(client, Arc::as_ptr(&ctx) as *mut std::ffi::c_void, &cbs);
            for front in &fronts {
                ffi_md::ctp_md_register_front(client, front.as_ptr());
            }
            ffi_md::ctp_md_init(client);
        }
        *self.handle.lock().unwrap_or_else(|e| e.into_inner()) = Some(MdHandle { client, ctx });
        tracing::info!(
            fronts = ?self.config.front_addrs,
            broker = %self.config.broker_id,
            "CTP 行情网关已启动"
        );
        Ok(())
    }

    #[cfg(not(feature = "ctp"))]
    pub fn start(&self) -> GatewayResult<()> {
        Err(GatewayError::FeatureDisabled)
    }

    /// 动态追加订阅：网关已启动即生效；未登录时只记入期望表，登录后自动补订阅。
    #[cfg(feature = "ctp")]
    pub fn subscribe(&self, instruments: &[InstrumentId]) -> GatewayResult<()> {
        let guard = self.handle.lock().unwrap_or_else(|e| e.into_inner());
        let Some(h) = guard.as_ref() else {
            return Err(GatewayError::Config("CTP 行情网关未启动".into()));
        };
        // 只对新增合约下发订阅：已在表里的重复订阅只会换来一串重复回报。
        let added: Vec<InstrumentId> = {
            let mut desired = h.ctx.desired.lock().unwrap_or_else(|e| e.into_inner());
            let mut added = Vec::new();
            for id in instruments {
                if !desired.contains(id) {
                    desired.push(id.clone());
                    added.push(id.clone());
                }
            }
            added
        };
        if h.ctx.logged_in.load(Ordering::SeqCst) && !added.is_empty() {
            // SAFETY: client 由 handle 保活；登录后订阅 API 可安全调用。
            unsafe { send_subscribe(h.client, &added, false) };
        }
        Ok(())
    }

    #[cfg(not(feature = "ctp"))]
    pub fn subscribe(&self, _instruments: &[InstrumentId]) -> GatewayResult<()> {
        Err(GatewayError::FeatureDisabled)
    }

    /// 动态取消订阅；返回取消后是否已无任何订阅（调用方可据此停止网关）。
    #[cfg(feature = "ctp")]
    pub fn unsubscribe(&self, instruments: &[InstrumentId]) -> GatewayResult<bool> {
        let guard = self.handle.lock().unwrap_or_else(|e| e.into_inner());
        let Some(h) = guard.as_ref() else {
            return Ok(true);
        };
        let (remaining, removed) = {
            let mut desired = h.ctx.desired.lock().unwrap_or_else(|e| e.into_inner());
            let removed = desired.iter().any(|id| instruments.contains(id));
            desired.retain(|id| !instruments.contains(id));
            (desired.len(), removed)
        };
        if removed && h.ctx.logged_in.load(Ordering::SeqCst) {
            // SAFETY: 同上；未登录时无需退订，重连后也不会再补订阅。
            unsafe { send_subscribe(h.client, instruments, true) };
        }
        Ok(remaining == 0)
    }

    #[cfg(not(feature = "ctp"))]
    pub fn unsubscribe(&self, _instruments: &[InstrumentId]) -> GatewayResult<bool> {
        Ok(true)
    }

    /// 当前期望订阅的合约数量。
    #[cfg(feature = "ctp")]
    pub fn subscribe_count(&self) -> usize {
        let guard = self.handle.lock().unwrap_or_else(|e| e.into_inner());
        guard.as_ref().map_or(0, |h| {
            h.ctx
                .desired
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .len()
        })
    }

    #[cfg(not(feature = "ctp"))]
    pub fn subscribe_count(&self) -> usize {
        0
    }

    /// 停止并释放 API。只调用 `Release()`——`Join()` 不能在 `Release` 之后调用。
    pub fn stop(&self) {
        #[cfg(feature = "ctp")]
        {
            let taken = self.handle.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(h) = taken {
                // SAFETY: 指针由 ctp_md_create 创建且只释放一次。
                unsafe { ffi_md::ctp_md_release(h.client) };
                drop(h.ctx);
                tracing::info!("CTP 行情网关已停止");
            }
        }
        self.started.store(false, Ordering::SeqCst);
    }
}

impl Drop for MdGateway {
    fn drop(&mut self) {
        self.stop();
    }
}

/* ------------------------------ CTP 实现 ------------------------------ */

#[cfg(feature = "ctp")]
use crate::ffi_md;

#[cfg(feature = "ctp")]
struct MdHandle {
    client: *mut ffi_md::CtpMdClient,
    ctx: Arc<MdCtx>,
}

// SAFETY: CTP 请求接口线程安全；句柄只在本模块互斥锁内读写。
#[cfg(feature = "ctp")]
unsafe impl Send for MdHandle {}
#[cfg(feature = "ctp")]
unsafe impl Sync for MdHandle {}

#[cfg(feature = "ctp")]
struct MdCtx {
    cfg: CtpMdConfig,
    tx: Sender<Tick>,
    specs: Arc<dyn SpecSource>,
    calendar: TradingCalendar,
    /// 期望订阅的合约；登录/断线重连后按此表补订阅。
    desired: std::sync::Mutex<Vec<InstrumentId>>,
    logged_in: AtomicBool,
}

#[cfg(feature = "ctp")]
unsafe extern "C" fn on_connected(client: *mut ffi_md::CtpMdClient, ud: *mut std::ffi::c_void) {
    crate::guard_callback("md::on_connected", || {
        unsafe { on_connected_inner(client, ud) };
    });
}

#[cfg(feature = "ctp")]
unsafe fn on_connected_inner(client: *mut ffi_md::CtpMdClient, ud: *mut std::ffi::c_void) {
    use std::ffi::c_char;
    let ctx = unsafe { &*(ud as *const MdCtx) };
    tracing::info!("CTP 行情前置已连接，发起登录");
    let broker = cb_cstr(&ctx.cfg.broker_id);
    let user = cb_cstr(&ctx.cfg.user_id);
    let pwd = cb_cstr(&ctx.cfg.password);
    // SAFETY: client 由 CTP 回调传入，保证有效；CString 在调用期间存活。
    let ret = unsafe {
        ffi_md::ctp_md_req_login(
            client,
            broker.as_ptr() as *const c_char,
            user.as_ptr() as *const c_char,
            pwd.as_ptr() as *const c_char,
        )
    };
    if ret <= 0 {
        tracing::error!(ret, "ReqUserLogin 调用失败");
    }
}

#[cfg(feature = "ctp")]
unsafe extern "C" fn on_login(
    client: *mut ffi_md::CtpMdClient,
    ud: *mut std::ffi::c_void,
    error_id: i32,
    error_msg: *const std::ffi::c_char,
    _trading_day: *const std::ffi::c_char,
    _front_id: i32,
    _session_id: i32,
) {
    crate::guard_callback("md::on_login", || {
        unsafe { on_login_inner(client, ud, error_id, error_msg) };
    });
}

#[cfg(feature = "ctp")]
unsafe fn on_login_inner(
    client: *mut ffi_md::CtpMdClient,
    ud: *mut std::ffi::c_void,
    error_id: i32,
    error_msg: *const std::ffi::c_char,
) {
    let ctx = unsafe { &*(ud as *const MdCtx) };
    // SAFETY: error_msg 是 CTP 回填的合法 C 字符串或空指针。
    let msg = unsafe { ffi_md::ptr_cstr(error_msg) };
    if error_id != 0 {
        tracing::error!(error_id, %msg, "CTP 行情登录失败");
        return;
    }
    tracing::info!("CTP 行情登录成功，开始订阅");
    ctx.logged_in.store(true, Ordering::SeqCst);
    unsafe { subscribe_desired(client, ctx) };
}

/// 按期望订阅表发送订阅（登录或断线重连后调用）。
#[cfg(feature = "ctp")]
unsafe fn subscribe_desired(client: *mut ffi_md::CtpMdClient, ctx: &MdCtx) {
    let ids: Vec<InstrumentId> = ctx
        .desired
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    unsafe { send_subscribe(client, &ids, false) };
}

/// 发送订阅/退订请求；`unsubscribe=true` 时走 UnSubscribeMarketData。
#[cfg(feature = "ctp")]
unsafe fn send_subscribe(
    client: *mut ffi_md::CtpMdClient,
    instruments: &[InstrumentId],
    unsubscribe: bool,
) {
    use std::ffi::c_char;
    let mut ids: Vec<std::ffi::CString> = instruments.iter().map(|i| cb_cstr(i.symbol())).collect();
    if ids.is_empty() {
        return;
    }
    let mut ptrs: Vec<*mut c_char> = ids.iter_mut().map(|s| s.as_ptr() as *mut c_char).collect();
    // SAFETY: 指针数组与字符串在调用期间存活。
    let ret = unsafe {
        if unsubscribe {
            ffi_md::ctp_md_unsubscribe(client, ptrs.as_mut_ptr(), ptrs.len() as i32)
        } else {
            ffi_md::ctp_md_subscribe(client, ptrs.as_mut_ptr(), ptrs.len() as i32)
        }
    };
    if ret <= 0 {
        if unsubscribe {
            tracing::error!(ret, "UnSubscribeMarketData 调用失败");
        } else {
            tracing::error!(ret, "SubscribeMarketData 调用失败");
        }
    } else {
        tracing::info!(count = ptrs.len(), unsubscribe, "CTP 行情订阅请求已发送");
    }
}

#[cfg(feature = "ctp")]
unsafe extern "C" fn on_tick(
    _client: *mut ffi_md::CtpMdClient,
    ud: *mut std::ffi::c_void,
    raw: *const ffi_md::CtpMdTick,
) {
    crate::guard_callback("md::on_tick", || {
        unsafe { on_tick_inner(ud, raw) };
    });
}

#[cfg(feature = "ctp")]
unsafe fn on_tick_inner(ud: *mut std::ffi::c_void, raw: *const ffi_md::CtpMdTick) {
    if raw.is_null() {
        return;
    }
    let ctx = unsafe { &*(ud as *const MdCtx) };
    // SAFETY: raw 由 CTP 在回调期间持有，只读。
    let raw = unsafe { &*raw };
    if let Some(tick) = build_tick(raw, ctx.specs.as_ref(), &ctx.calendar) {
        // 登录时 CTP 会重放流文件里的历史行情，几天前的 tick 会让界面价格、
        // 成交量、盘口跳回过去。真实行情源直接丢弃明显过旧的 tick；
        // 7×24 仿真源按虚拟时钟推进，由配置关闭该过滤。
        if ctx.cfg.drop_stale_ticks {
            let age = chrono::Local::now().naive_local() - tick.dt;
            if age.num_seconds() > STALE_TICK_SECS {
                tracing::debug!(
                    instrument = %tick.instrument,
                    dt = %tick.dt,
                    age_secs = age.num_seconds(),
                    "丢弃重放的过旧行情"
                );
                return;
            }
        }
        // 通道有界，队列满时这里会短暂阻塞回调线程，形成反压；
        // 接收端已关闭（会话结束）才会返回错误。
        if ctx.tx.send(tick).is_err() {
            tracing::debug!("行情接收端已关闭，丢弃 tick");
        }
    }
}

#[cfg(feature = "ctp")]
unsafe extern "C" fn on_disconnected(
    _client: *mut ffi_md::CtpMdClient,
    ud: *mut std::ffi::c_void,
    reason: i32,
) {
    crate::guard_callback("md::on_disconnected", || {
        unsafe { on_disconnected_inner(ud, reason) };
    });
}

#[cfg(feature = "ctp")]
unsafe fn on_disconnected_inner(ud: *mut std::ffi::c_void, reason: i32) {
    let ctx = unsafe { &*(ud as *const MdCtx) };
    ctx.logged_in.store(false, Ordering::SeqCst);
    tracing::warn!(reason, "CTP 行情前置断开，SDK 将自动重连");
}

#[cfg(feature = "ctp")]
unsafe extern "C" fn on_heartbeat_warning(
    _client: *mut ffi_md::CtpMdClient,
    _ud: *mut std::ffi::c_void,
    lapse: i32,
) {
    crate::guard_callback("md::on_heartbeat_warning", || {
        tracing::warn!(lapse, "CTP 行情心跳超时");
    });
}

#[cfg(feature = "ctp")]
unsafe extern "C" fn on_sub_result(
    _client: *mut ffi_md::CtpMdClient,
    _ud: *mut std::ffi::c_void,
    instrument: *const std::ffi::c_char,
    error_id: i32,
    error_msg: *const std::ffi::c_char,
    _is_last: i32,
    is_unsub: i32,
) {
    crate::guard_callback("md::on_sub_result", || {
        // SAFETY: 两个指针都是 CTP 回填的 C 字符串或空指针。
        let (id, msg) = unsafe { (ffi_md::ptr_cstr(instrument), ffi_md::ptr_cstr(error_msg)) };
        if error_id != 0 {
            tracing::warn!(error_id, %msg, instrument = %id, is_unsub, "CTP 订阅失败");
        } else {
            tracing::debug!(instrument = %id, is_unsub, "CTP 订阅成功");
        }
    });
}

#[cfg(feature = "ctp")]
unsafe extern "C" fn on_error(
    _client: *mut ffi_md::CtpMdClient,
    _ud: *mut std::ffi::c_void,
    error_id: i32,
    error_msg: *const std::ffi::c_char,
) {
    crate::guard_callback("md::on_error", || {
        // SAFETY: error_msg 是 CTP 回填的合法 C 字符串或空指针。
        let msg = unsafe { ffi_md::ptr_cstr(error_msg) };
        tracing::error!(error_id, %msg, "CTP 行情错误回报");
    });
}

/// C 行情结构 → 领域 [`Tick`]。
///
/// - 自然日优先用 `ActionDay`（夜盘时它才是真实日历日，`TradingDay` 已是下一交易日）；
/// - 价格按合约最小变动价位整数化，取不到规格时按 1.0 兜底。
#[cfg(feature = "ctp")]
fn build_tick(
    raw: &ffi_md::CtpMdTick,
    specs: &dyn SpecSource,
    calendar: &TradingCalendar,
) -> Option<Tick> {
    // SAFETY: raw 是 C 侧合法结构体，fixed_cstr 只读定长数组。
    let symbol = unsafe { ffi_md::fixed_cstr(&raw.instrument_id) };
    if symbol.is_empty() {
        return None;
    }
    // SAFETY: 同上。
    let exchange = unsafe { ffi_md::fixed_cstr(&raw.exchange_id) };
    let id = InstrumentId::new(exchange, symbol);
    let tick_size = specs.tick_size(&id);

    // SAFETY: 同上。
    let action_day = unsafe { ffi_md::fixed_cstr(&raw.action_day) };
    // SAFETY: 同上。
    let trading_day_raw = unsafe { ffi_md::fixed_cstr(&raw.trading_day) };
    // SAFETY: 同上。
    let update_time = unsafe { ffi_md::fixed_cstr(&raw.update_time) };
    let date = NaiveDate::parse_from_str(&action_day, "%Y%m%d").ok()?;
    let dt = parse_time(date, &update_time, raw.update_millisec)?;
    let trading_day = NaiveDate::parse_from_str(&trading_day_raw, "%Y%m%d")
        .unwrap_or_else(|_| calendar.trading_day_of(dt));

    let px = |v: f64| yixin_core::Price::from_f64(v, tick_size);
    let opt_px = |v: f64| (v > 0.0).then(|| px(v));
    // CTP 用极大值表示空档，过滤后按档位顺序保留有效盘口。
    let levels = |prices: &[f64; ffi_md::CTP_MD_DEPTH],
                  volumes: &[i64; ffi_md::CTP_MD_DEPTH]|
     -> Vec<yixin_core::DepthLevel> {
        prices
            .iter()
            .zip(volumes.iter())
            .filter(|(p, _)| **p > 0.0 && **p < 1.0e12)
            .map(|(p, v)| yixin_core::DepthLevel {
                price: px(*p),
                volume: (*v).max(0),
            })
            .collect()
    };

    Some(Tick {
        instrument: id,
        trading_day,
        dt,
        last: px(raw.last_price),
        open: px(raw.open_price),
        high: px(raw.highest_price),
        low: px(raw.lowest_price),
        pre_close: px(raw.pre_close_price),
        volume: raw.volume,
        open_interest: raw.open_interest.round() as i64,
        bid1: opt_px(raw.bid_price[0]),
        ask1: opt_px(raw.ask_price[0]),
        limit_up: opt_px(raw.upper_limit_price),
        limit_down: opt_px(raw.lower_limit_price),
        bids: levels(&raw.bid_price, &raw.bid_volume),
        asks: levels(&raw.ask_price, &raw.ask_volume),
    })
}

#[cfg(feature = "ctp")]
fn parse_time(date: NaiveDate, time: &str, millisec: i32) -> Option<chrono::NaiveDateTime> {
    use chrono::{NaiveTime, Timelike};
    let t = NaiveTime::parse_from_str(time, "%H:%M:%S").ok()?;
    let ms = millisec.clamp(0, 999) as u32;
    Some(
        date.and_time(t)
            .with_nanosecond(ms * 1_000_000)
            .unwrap_or_else(|| date.and_time(t)),
    )
}

#[cfg(feature = "ctp")]
fn to_cstring(s: &str) -> Result<std::ffi::CString, GatewayError> {
    std::ffi::CString::new(s).map_err(|_| GatewayError::NulByte(s.into()))
}

#[cfg(feature = "ctp")]
fn cb_cstr(s: &str) -> std::ffi::CString {
    std::ffi::CString::new(s).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_default_is_safe() {
        let cfg = CtpMdConfig::default();
        assert!(!cfg.production_mode, "默认测评环境，避免误连实盘");
        assert!(cfg.instruments.is_empty());
    }

    #[cfg(not(feature = "ctp"))]
    #[test]
    fn start_without_feature_is_disabled() {
        let (gw, _rx) = MdGateway::new(
            CtpMdConfig::default(),
            Arc::new(NoSpecs),
            TradingCalendar::default(),
        );
        assert!(matches!(gw.start(), Err(GatewayError::FeatureDisabled)));
        assert!(!gw.is_started());
    }

    struct NoSpecs;

    impl SpecSource for NoSpecs {
        fn spec(&self, _id: &InstrumentId) -> Option<yixin_core::InstrumentSpec> {
            None
        }
    }
}
