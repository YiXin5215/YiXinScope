//! CTP 交易网关（TraderApi）。
//!
//! 关键点（都是踩过坑的）：
//! - `OrderRef` 必须**跨进程持久化**，重启后从上次的位置继续自增，否则柜台会撞号拒单；
//! - CTP 查询接口限流很严：同一接口只允许一条在途，应答回来再补发（[`QueryGate`]）；
//! - 报单前置流程是「认证 → 登录 → 结算单确认」，任何一步没做完都不能报单；
//! - 回调线程只做转换 + 投递 [`Event`]，账户/持仓以柜台回报为准。
//!
//! 文件分工：会话迁移（连接/认证/登录/结算）在 [`session`]；报单回报与
//! 路由重建在 [`orders`]；串行查询泵与资金/持仓/合约应答在 [`query`]。
//! 本文件保留网关外壳（启动/停止/快照/OrderRouter）与共享状态类型。

use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use chrono::NaiveDate;
use crossbeam_channel::{Receiver, Sender, bounded};
use fs4::fs_std::FileExt;
use serde::{Deserialize, Serialize};
use yixin_core::{
    Account, Direction, Event, InstrumentId, Money, Offset, OptionSpec, Order, OrderId,
    OrderRequest, OrderRouter, OrderStatus, OrderType, Position, RouterError, SpecSource, Trade,
    TradingCalendar,
};

use crate::error::{GatewayError, GatewayResult};

#[cfg(feature = "ctp")]
mod orders;
#[cfg(feature = "ctp")]
mod query;
#[cfg(feature = "ctp")]
mod session;

#[cfg(feature = "ctp")]
use orders::{on_error, on_fill, on_order, on_order_action_err, on_order_insert_err};
#[cfg(feature = "ctp")]
use query::{
    PendingAccount, on_account, on_instrument, on_position, query_account, query_instruments,
    query_orders, query_position, query_trades,
};
#[cfg(feature = "ctp")]
use session::{
    login, login_due, on_authenticate, on_connected, on_disconnected, on_login, on_settle_confirm,
    settle_confirm,
};

/// 交易事件通道容量：委托/成交回报量远小于行情，4k 足够缓冲消费端的短暂停顿。
const EVENT_CHANNEL_CAPACITY: usize = 4_096;

/// CTP 交易接入配置。
#[derive(Debug, Clone)]
pub struct CtpTdConfig {
    /// 交易前置地址（可多个）。
    pub front_addrs: Vec<String>,
    pub broker_id: String,
    pub user_id: String,
    pub password: String,
    /// 客户端认证标识（CTP 6.7 起实盘必备）。
    pub app_id: String,
    /// 客户端认证码；留空则跳过认证（老柜台）。
    pub auth_code: String,
    /// 上报给柜台的产品信息。
    pub product_info: String,
    /// 投资者账号；留空时取 `user_id`。
    pub investor_id: String,
    /// 流文件目录（需可写）。
    pub flow_path: String,
    /// true=生产版本，false=测评版本。
    pub production_mode: bool,
    /// `OrderRef` 持久化文件，保证重启不撞号。
    pub order_ref_file: PathBuf,
}

impl Default for CtpTdConfig {
    fn default() -> Self {
        CtpTdConfig {
            front_addrs: Vec::new(),
            broker_id: String::new(),
            user_id: String::new(),
            password: String::new(),
            app_id: String::new(),
            auth_code: String::new(),
            product_info: String::new(),
            investor_id: String::new(),
            flow_path: "./flow/td".into(),
            production_mode: false,
            order_ref_file: PathBuf::from("data/orders/order_ref.json"),
        }
    }
}

impl CtpTdConfig {
    pub fn investor_id(&self) -> &str {
        if self.investor_id.is_empty() {
            &self.user_id
        } else {
            &self.investor_id
        }
    }

    fn needs_auth(&self) -> bool {
        !self.app_id.is_empty() && !self.auth_code.is_empty()
    }
}

/// 交易侧快照，供 UI 展示。
#[derive(Debug, Clone, Serialize, Deserialize, ts_rs::TS)]
pub struct TdSnapshot {
    pub logged_in: bool,
    pub settle_confirmed: bool,
    pub trading_day: Option<NaiveDate>,
    pub account: Account,
    pub positions: Vec<Position>,
    pub orders: Vec<Order>,
    /// 连接健康度（状态、重连次数、最后回报时间）。
    pub health: crate::health::GatewayHealth,
    /// 柜台回报里出现、但本地路由表没有的 `OrderRef`（多为重启前下的单）。
    pub untracked_order_refs: Vec<String>,
    /// 柜台成交明细（按 TradeID 去重）。
    pub fills: Vec<Trade>,
}

impl TdSnapshot {
    pub fn empty() -> Self {
        TdSnapshot {
            logged_in: false,
            settle_confirmed: false,
            trading_day: None,
            account: Account::new(Money::ZERO),
            positions: Vec::new(),
            orders: Vec::new(),
            health: crate::health::GatewayHealth::new(),
            untracked_order_refs: Vec::new(),
            fills: Vec::new(),
        }
    }

    pub fn is_trading_enabled(&self) -> bool {
        self.logged_in && self.settle_confirmed
    }
}

/// `ReqQryInstrument` 返回的一条合约信息。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TdInstrument {
    /// 规范化后的合约代码（如 `rb2601`、`MA605`、`rb2612C2750`）。
    pub instrument: InstrumentId,
    pub exchange: String,
    pub tick_size: f64,
    pub multiplier: i64,
    /// 期权属性；期货为 `None`。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub option: Option<OptionSpec>,
}

/// 交易网关。实现 [`OrderRouter`]，可直接交给引擎。
pub struct TdGateway {
    config: CtpTdConfig,
    specs: Arc<dyn SpecSource>,
    calendar: TradingCalendar,
    tx: Sender<Event>,
    started: AtomicBool,
    #[cfg(feature = "ctp")]
    handle: std::sync::Mutex<Option<TdHandle>>,
}

impl TdGateway {
    /// 创建网关并返回事件接收端（委托回报、错误日志）。
    ///
    /// 通道有界：消费端卡住时给 CTP 回调线程反压，避免事件无限堆积。
    pub fn new(
        config: CtpTdConfig,
        specs: Arc<dyn SpecSource>,
        calendar: TradingCalendar,
    ) -> (Self, Receiver<Event>) {
        let (tx, rx) = bounded(EVENT_CHANNEL_CAPACITY);
        (
            TdGateway {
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

    pub fn config(&self) -> &CtpTdConfig {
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

    /// 启动：创建 API → 注册前置 → `Init()`（后续认证/登录在回调里自动完成）。
    #[cfg(feature = "ctp")]
    pub fn start(&self) -> GatewayResult<()> {
        if self.started.swap(true, Ordering::SeqCst) {
            return Err(GatewayError::Config("CTP 交易网关已经启动".into()));
        }
        let fail = |e: GatewayError| {
            self.started.store(false, Ordering::SeqCst);
            e
        };
        if self.config.front_addrs.is_empty() {
            return Err(fail(GatewayError::Config("缺少交易前置地址".into())));
        }
        if self.config.broker_id.is_empty() || self.config.user_id.is_empty() {
            return Err(fail(GatewayError::Config(
                "缺少 broker_id / user_id".into(),
            )));
        }
        // 旧私有流会在登录时重放：过期委托/成交被重新推送，查询泵与本地账本
        // 都会拿到旧口径。先归档旧目录再建空目录；归档失败不阻塞连接。
        crate::flow::rotate(&self.config.flow_path).map_err(|e| {
            fail(GatewayError::Config(format!(
                "无法创建流目录 {}: {e}",
                self.config.flow_path
            )))
        })?;

        let flow = gw_cstring(&self.config.flow_path)?;
        let fronts = self
            .config
            .front_addrs
            .iter()
            .map(|f| gw_cstring(f))
            .collect::<Result<Vec<_>, _>>()?;

        // SAFETY: flow 在调用期间存活，CTP 内部会拷贝。
        let client =
            unsafe { ffi_td::ctp_trade_create(flow.as_ptr(), self.config.production_mode as i32) };
        if client.is_null() {
            return Err(fail(GatewayError::Config(
                "CreateFtdcTraderApi 返回空指针".into(),
            )));
        }

        let ctx = Arc::new(TdCtx {
            cfg: self.config.clone(),
            specs: self.specs.clone(),
            tx: self.tx.clone(),
            state: std::sync::Mutex::new(TdState::new()),
            qry: std::sync::Mutex::new(QueryGate::default()),
        });

        let cbs = ffi_td::CtpTradeCallbacks {
            on_connected: Some(on_connected),
            on_disconnected: Some(on_disconnected),
            on_authenticate: Some(on_authenticate),
            on_login: Some(on_login),
            on_settle_confirm: Some(on_settle_confirm),
            on_order: Some(on_order),
            on_fill: Some(on_fill),
            on_account: Some(on_account),
            on_position: Some(on_position),
            on_instrument: Some(on_instrument),
            on_order_insert_err: Some(on_order_insert_err),
            on_order_action_err: Some(on_order_action_err),
            on_error: Some(on_error),
        };

        // SAFETY: client 非空；ctx 由 handle 的 Arc 保活；fronts 由 bridge 自留副本。
        unsafe {
            ffi_td::ctp_trade_set_callbacks(
                client,
                Arc::as_ptr(&ctx) as *mut std::ffi::c_void,
                &cbs,
            );
            for front in &fronts {
                ffi_td::ctp_trade_register_front(client, front.as_ptr());
            }
            ffi_td::ctp_trade_init(client);
        }
        *self.handle.lock().unwrap_or_else(|e| e.into_inner()) = Some(TdHandle { client, ctx });
        tracing::info!(
            broker = %self.config.broker_id,
            user = %self.config.user_id,
            "CTP 交易网关已启动"
        );
        Ok(())
    }

    #[cfg(not(feature = "ctp"))]
    pub fn start(&self) -> GatewayResult<()> {
        Err(GatewayError::FeatureDisabled)
    }

    pub fn stop(&self) {
        #[cfg(feature = "ctp")]
        {
            let taken = self.handle.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(h) = taken {
                // SAFETY: 指针由 ctp_trade_create 创建且只释放一次。
                // 只调 Release：它会删除 API 对象并结束内部线程，之后再 Join 会崩。
                unsafe { ffi_td::ctp_trade_release(h.client) };
                drop(h.ctx);
                tracing::info!("CTP 交易网关已停止");
            }
        }
        self.started.store(false, Ordering::SeqCst);
    }

    /// 请求尽快刷新一次柜台数据。
    ///
    /// 真正的查询由心跳里的串行查询泵发出（柜台同时只允许一个未完成查询，
    /// 连发会被 `-2` 拒掉），这里只把泵的下一次派发时间提前。
    #[cfg(feature = "ctp")]
    pub fn refresh(&self) -> GatewayResult<()> {
        let guard = self.handle.lock().unwrap_or_else(|e| e.into_inner());
        let Some(h) = guard.as_ref() else {
            return Err(GatewayError::NotConnected);
        };
        let st = lock(&h.ctx.state);
        if !st.logged_in {
            return Err(GatewayError::NotLoggedIn);
        }
        drop(st);
        lock(&h.ctx.state).last_query_ms = 0;
        Ok(())
    }

    #[cfg(not(feature = "ctp"))]
    pub fn refresh(&self) -> GatewayResult<()> {
        Err(GatewayError::FeatureDisabled)
    }

    pub fn snapshot(&self) -> TdSnapshot {
        #[cfg(feature = "ctp")]
        {
            let guard = self.handle.lock().unwrap_or_else(|e| e.into_inner());
            match guard.as_ref() {
                Some(h) => {
                    let mut st = lock(&h.ctx.state);
                    // 柜台登录失败不会自动重试：用快照轮询当心跳做退避重发，
                    // 否则界面会一直停在「等待登录与结算确认」。
                    if login_due(&st) {
                        st.login_attempt_ms = now_ms();
                        tracing::warn!(
                            failures = st.login_failures,
                            "CTP 登录未完成，重发登录请求"
                        );
                        // SAFETY: client 有效；登录请求不访问共享状态。
                        let ret = unsafe { login(h.client, &h.ctx) };
                        if ret <= 0 {
                            st.health.note_error(
                                chrono::Local::now().naive_local(),
                                format!("登录请求发送失败（ret={ret}）"),
                            );
                        }
                    } else if st.logged_in
                        && !st.settle_confirmed
                        && now_ms().saturating_sub(st.settle_attempt_ms) >= SETTLE_SILENCE_MS
                    {
                        // 登录成功但结算确认没有应答，同样重发，否则永远停在
                        // 「等待登录与结算确认」。
                        st.settle_attempt_ms = now_ms();
                        // 静默无应答也要落到 last_error：否则界面只剩一个不动
                        // 的「结算确认中」，看不出柜台到底有没有回话。
                        st.health.note_error(
                            chrono::Local::now().naive_local(),
                            "结算确认无应答，已自动重发（请检查投资者账号与 flow 流文件）",
                        );
                        tracing::warn!("CTP 结算确认未应答，重发确认请求");
                        // SAFETY: client 有效；确认请求不访问共享状态。
                        let ret = unsafe { settle_confirm(h.client, &h.ctx) };
                        if ret <= 0 {
                            st.health.note_error(
                                chrono::Local::now().naive_local(),
                                format!("结算确认请求发送失败（ret={ret}），请检查投资者账号"),
                            );
                        }
                    }
                    // 快照出口统一计算查询超时，前端直接读 `query_stale`。
                    st.health
                        .refresh_query_stale(chrono::Local::now().naive_local());
                    // 查询泵：柜台同时只处理一个查询请求（SimNow 会直接返回
                    // -2「未处理请求超过许可数」），因此每次心跳只派发一个，
                    // 且保持 1 秒以上间隔。先查持仓，资金其次。
                    let mut dispatch = None;
                    if st.logged_in && st.settle_confirmed {
                        let now = now_ms();
                        // 柜台同时只允许一个未完成查询：上一笔还没应答就等下一轮，
                        // 连发会被 -2「未处理请求超过许可数」拒掉。
                        let idle = !lock(&h.ctx.qry).any_inflight(now);
                        if idle && now.saturating_sub(st.last_query_ms) >= QUERY_GAP_MS {
                            dispatch = Some(st.query_step);
                            st.query_step = (st.query_step + 1) % QUERY_STEPS;
                            st.last_query_ms = now;
                        }
                    }
                    let mut orders: Vec<Order> = st.orders.values().cloned().collect();
                    orders.sort_by_key(|o| o.id);
                    let mut untracked_order_refs: Vec<String> =
                        st.untracked.iter().cloned().collect();
                    untracked_order_refs.sort_unstable();
                    let mut fills: Vec<Trade> = st.fills.values().cloned().collect();
                    fills.sort_by(|a, b| a.ts.cmp(&b.ts).then_with(|| a.id.cmp(&b.id)));
                    let snap = TdSnapshot {
                        logged_in: st.logged_in,
                        settle_confirmed: st.settle_confirmed,
                        trading_day: NaiveDate::parse_from_str(&st.trading_day, "%Y%m%d").ok(),
                        account: st.account,
                        positions: st.positions.clone(),
                        orders,
                        health: st.health.clone(),
                        untracked_order_refs,
                        fills,
                    };
                    drop(st);
                    if let Some(step) = dispatch {
                        // SAFETY: client 有效；查询接口线程安全。
                        let sent = unsafe {
                            match step {
                                0 => query_position(h.client, &h.ctx),
                                1 => query_account(h.client, &h.ctx),
                                2 => query_orders(h.client, &h.ctx),
                                3 => query_trades(h.client, &h.ctx),
                                _ => query_instruments(h.client, &h.ctx),
                            }
                        };
                        // 失败也继续轮转：卡在同一步会让后面的查询永远排不上，
                        // 下一轮（约 6 秒后）会自然重试。
                        if !sent {
                            tracing::debug!(step, "CTP 查询被柜台拒绝，下一轮重试");
                        }
                    }
                    snap
                }
                None => TdSnapshot::empty(),
            }
        }
        #[cfg(not(feature = "ctp"))]
        {
            TdSnapshot::empty()
        }
    }

    /// 已拉取到的合约表（`ReqQryInstrument` 回报）；未启动时为空。
    pub fn instruments(&self) -> Vec<TdInstrument> {
        #[cfg(feature = "ctp")]
        {
            let guard = self.handle.lock().unwrap_or_else(|e| e.into_inner());
            match guard.as_ref() {
                Some(h) => lock(&h.ctx.state).instruments.clone(),
                None => Vec::new(),
            }
        }
        #[cfg(not(feature = "ctp"))]
        {
            Vec::new()
        }
    }

    /// 合约表是否已收齐（`is_last` 已到）。
    pub fn instruments_ready(&self) -> bool {
        #[cfg(feature = "ctp")]
        {
            let guard = self.handle.lock().unwrap_or_else(|e| e.into_inner());
            match guard.as_ref() {
                Some(h) => lock(&h.ctx.state).instruments_ready,
                None => false,
            }
        }
        #[cfg(not(feature = "ctp"))]
        {
            false
        }
    }
}

impl Drop for TdGateway {
    fn drop(&mut self) {
        self.stop();
    }
}

/* ------------------------------ OrderRouter ------------------------------ */

#[cfg(feature = "ctp")]
impl OrderRouter for TdGateway {
    fn place_order(&self, req: OrderRequest) -> Result<OrderId, RouterError> {
        let guard = self.handle.lock().unwrap_or_else(|e| e.into_inner());
        let Some(h) = guard.as_ref() else {
            return Err(RouterError::NotConnected);
        };
        let ctx = &h.ctx;

        let (trading_day, ready) = {
            let st = lock(&ctx.state);
            (st.trading_day.clone(), st.logged_in && st.settle_confirmed)
        };
        if !ready {
            return Err(RouterError::NotConnected);
        }
        if req.qty <= 0 {
            return Err(RouterError::Rejected("手数必须大于 0".into()));
        }
        if req.offset.is_close() && req.price.is_none() && req.order_type == OrderType::Limit {
            return Err(RouterError::Rejected("限价单缺少价格".into()));
        }
        let spec = self
            .specs
            .spec(&req.instrument)
            .ok_or_else(|| RouterError::Rejected("缺少合约规格".into()))?;

        let order_ref = allocate_order_ref(&self.config.order_ref_file, &trading_day)
            .map_err(|e| RouterError::Internal(e.to_string()))?;
        let limit_price = req.price.map(|p| p.to_f64(spec.tick_size)).unwrap_or(0.0);

        let broker = cstring(&self.config.broker_id)?;
        let investor = cstring(self.config.investor_id())?;
        let exchange = cstring(req.instrument.exchange())?;
        let instrument = cstring(req.instrument.symbol())?;
        let ord_ref = cstring(&order_ref)?;
        let volume = req.qty.min(i32::MAX as i64) as i32;
        let (ioc, fok) = ioc_flags(req.order_type);

        // 先登记路由再发单：柜台回报可能比本函数返回更早到达，
        // 未登记会被当成「重启前遗留委托」重复接管。
        let now = chrono::Local::now().naive_local();
        let id = {
            let mut st = lock(&ctx.state);
            st.next_id += 1;
            let id = st.next_id;
            st.orders.insert(
                id,
                Order {
                    id,
                    request: req.clone(),
                    order_ref: order_ref.clone(),
                    order_sys_id: None,
                    status: OrderStatus::Submitted,
                    filled_qty: 0,
                    avg_fill_price: None,
                    created_at: now,
                    updated_at: now,
                    message: None,
                },
            );
            st.routes.insert(order_ref.clone(), id);
            id
        };

        // SAFETY: client 有效；CString 在调用期间存活。
        let ret = unsafe {
            ffi_td::ctp_trade_req_order_insert(
                h.client,
                ord_ref.as_ptr(),
                broker.as_ptr(),
                investor.as_ptr(),
                exchange.as_ptr(),
                instrument.as_ptr(),
                direction_to_ctp(req.direction),
                offset_to_ctp(req.offset),
                price_type_to_ctp(req.order_type),
                limit_price,
                volume,
                ioc,
                fok,
            )
        };
        if ret <= 0 {
            let mut st = lock(&ctx.state);
            st.routes.remove(&order_ref);
            st.orders.remove(&id);
            return Err(RouterError::SendFailed(format!(
                "ReqOrderInsert 返回 {ret}"
            )));
        }

        tracing::info!(order_id = id, %order_ref, instrument = %req.instrument, qty = req.qty, "CTP 报单已发出");
        Ok(id)
    }

    fn cancel_order(&self, id: OrderId) -> Result<(), RouterError> {
        let guard = self.handle.lock().unwrap_or_else(|e| e.into_inner());
        let Some(h) = guard.as_ref() else {
            return Err(RouterError::NotConnected);
        };
        let ctx = &h.ctx;
        let (order_ref, front_id, session_id, exchange, instrument, sys_id) = {
            let st = lock(&ctx.state);
            let Some(order) = st.orders.get(&id) else {
                return Err(RouterError::Rejected(format!("找不到委托 #{id}")));
            };
            (
                order.order_ref.clone(),
                st.front_id,
                st.session_id,
                order.request.instrument.exchange().to_string(),
                order.request.instrument.symbol().to_string(),
                order.order_sys_id.clone().unwrap_or_default(),
            )
        };

        let broker = cstring(&self.config.broker_id)?;
        let investor = cstring(self.config.investor_id())?;
        let exch = cstring(&exchange)?;
        let inst = cstring(&instrument)?;
        let sys = cstring(&sys_id)?;
        let ord_ref = cstring(&order_ref)?;

        // SAFETY: client 有效；CString 在调用期间存活。
        let ret = unsafe {
            ffi_td::ctp_trade_req_order_action(
                h.client,
                broker.as_ptr(),
                investor.as_ptr(),
                exch.as_ptr(),
                inst.as_ptr(),
                sys.as_ptr(),
                ord_ref.as_ptr(),
                front_id,
                session_id,
            )
        };
        if ret <= 0 {
            return Err(RouterError::SendFailed(format!(
                "ReqOrderAction 返回 {ret}"
            )));
        }
        tracing::info!(order_id = id, %order_ref, "CTP 撤单已发出");
        Ok(())
    }
}

#[cfg(not(feature = "ctp"))]
impl OrderRouter for TdGateway {
    fn place_order(&self, _req: OrderRequest) -> Result<OrderId, RouterError> {
        Err(RouterError::NotConnected)
    }

    fn cancel_order(&self, _id: OrderId) -> Result<(), RouterError> {
        Err(RouterError::NotConnected)
    }
}

#[cfg(feature = "ctp")]
fn cstring(s: &str) -> Result<std::ffi::CString, RouterError> {
    std::ffi::CString::new(s).map_err(|_| RouterError::Internal("参数含 NUL 字符".into()))
}

#[cfg(feature = "ctp")]
fn gw_cstring(s: &str) -> GatewayResult<std::ffi::CString> {
    std::ffi::CString::new(s).map_err(|_| GatewayError::NulByte(s.into()))
}

/// 把请求参数转成 C 字符串（临时值，调用期间存活即可）。
#[cfg(feature = "ctp")]
fn cb_cstr(s: &str) -> std::ffi::CString {
    std::ffi::CString::new(s).unwrap_or_default()
}

/* ------------------------------ CTP 实现 ------------------------------ */

#[cfg(feature = "ctp")]
use crate::ffi_td::{self, CtpTradeClient, CtpTradePosition};

#[cfg(feature = "ctp")]
struct TdHandle {
    client: *mut CtpTradeClient,
    ctx: Arc<TdCtx>,
}

// SAFETY: CTP 请求接口线程安全；句柄只在互斥锁内读写。
#[cfg(feature = "ctp")]
unsafe impl Send for TdHandle {}
#[cfg(feature = "ctp")]
unsafe impl Sync for TdHandle {}

#[cfg(feature = "ctp")]
#[derive(Debug)]
struct TdState {
    logged_in: bool,
    settle_confirmed: bool,
    trading_day: String,
    front_id: i32,
    session_id: i32,
    account: Account,
    positions: Vec<Position>,
    orders: std::collections::HashMap<OrderId, Order>,
    /// `OrderRef` → 本地订单号。
    routes: std::collections::HashMap<String, OrderId>,
    next_id: OrderId,
    /// 合约乘数缓存（来自 `ReqQryInstrument`）。
    multipliers: std::collections::HashMap<String, i64>,
    /// 合约表（来自 `ReqQryInstrument`）。
    instruments: Vec<TdInstrument>,
    /// 合约表是否已收齐（`is_last` 已到）。
    instruments_ready: bool,
    /// 持仓查询是多条回报，攒到 `is_last` 再合并。
    pending_positions: Vec<CtpTradePosition>,
    /// 资金查询是多条回报（多资金账户/多币种），攒到 `is_last` 再择优。
    pending_accounts: Vec<PendingAccount>,
    /// 上一批原始持仓：合约乘数后到时重算均价。
    last_positions: Vec<CtpTradePosition>,
    /// 连接健康度（状态、重连次数、最后回报时间）。
    health: crate::health::GatewayHealth,
    /// 柜台回报中出现、本地却没有路由的 `OrderRef`（重启前下的单）。
    untracked: std::collections::HashSet<String>,
    /// 成交明细，按 TradeID 去重（柜台断线重连后会重推）。
    fills: std::collections::HashMap<String, Trade>,
    /// 上一次全量委托查询时间（毫秒）。委托/成交只需登录后补齐一次，
    /// 之后靠推送增量更新，不必每次轮询都全量重查。
    orders_query_ms: u64,
    /// 上一次全量成交查询时间（毫秒）。
    trades_query_ms: u64,
    /// 上一次登录请求时间（毫秒），用于失败/无响应后的重试退避。
    login_attempt_ms: u64,
    /// 连续登录失败次数。
    login_failures: u32,
    /// 上一次结算确认请求时间（毫秒）。
    settle_attempt_ms: u64,
    /// 查询泵游标：0=持仓 1=资金 2=委托 3=成交 4=合约。
    query_step: u8,
    /// 上一次查询派发时间（毫秒）。柜台（尤其 SimNow）同时只允许一个
    /// 未完成查询，且每秒只能发一次，必须串行并保持间隔。
    last_query_ms: u64,
}

#[cfg(feature = "ctp")]
impl TdState {
    fn new() -> Self {
        TdState {
            logged_in: false,
            settle_confirmed: false,
            trading_day: String::new(),
            front_id: 0,
            session_id: 0,
            account: Account::new(Money::ZERO),
            positions: Vec::new(),
            orders: std::collections::HashMap::new(),
            routes: std::collections::HashMap::new(),
            next_id: 0,
            multipliers: std::collections::HashMap::new(),
            instruments: Vec::new(),
            instruments_ready: false,
            pending_positions: Vec::new(),
            pending_accounts: Vec::new(),
            last_positions: Vec::new(),
            health: crate::health::GatewayHealth::new(),
            untracked: std::collections::HashSet::new(),
            fills: std::collections::HashMap::new(),
            orders_query_ms: 0,
            trades_query_ms: 0,
            login_attempt_ms: 0,
            login_failures: 0,
            settle_attempt_ms: 0,
            query_step: 0,
            last_query_ms: 0,
        }
    }
}

#[cfg(feature = "ctp")]
struct TdCtx {
    cfg: CtpTdConfig,
    specs: Arc<dyn SpecSource>,
    tx: Sender<Event>,
    state: std::sync::Mutex<TdState>,
    qry: std::sync::Mutex<QueryGate>,
}

/// 单条查询接口的在途闸门：在途期间只记「待补」，应答回来再补发。
#[derive(Debug, Default, Clone, Copy)]
struct QrySlot {
    inflight: bool,
    again: bool,
    sent_at_ms: u64,
}

impl QrySlot {
    fn begin(&mut self, now_ms: u64) -> bool {
        if self.inflight && now_ms.saturating_sub(self.sent_at_ms) < QUERY_TIMEOUT_MS {
            self.again = true;
            return false;
        }
        self.inflight = true;
        self.again = false;
        self.sent_at_ms = now_ms;
        true
    }

    fn finish(&mut self) -> bool {
        self.inflight = false;
        self.again
    }
}

#[derive(Debug, Default)]
struct QueryGate {
    account: QrySlot,
    position: QrySlot,
    /// 资金查询是否回退为不过滤资金账号：按 AccountID+CNY 过滤的查询
    /// 若柜台不认（整批无记录），下一轮改用全量查询兜底。
    broad_account: bool,
}

impl QueryGate {
    /// 是否有查询仍在途（未超时）。柜台同时只允许一个未完成查询。
    fn any_inflight(&self, now_ms: u64) -> bool {
        [self.account, self.position]
            .iter()
            .any(|slot| slot.inflight && now_ms.saturating_sub(slot.sent_at_ms) < QUERY_TIMEOUT_MS)
    }
}

const QUERY_TIMEOUT_MS: u64 = 3_000;

/// 两条柜台查询之间的最小间隔：SimNow 限制每秒一次，且同时只允许一个
/// 未完成的查询，集中连发会直接返回 -2「未处理请求超过许可数」。
const QUERY_GAP_MS: u64 = 1_200;

/// 查询泵一轮的步数：持仓 / 资金 / 委托 / 成交 / 合约。
const QUERY_STEPS: u8 = 5;

/// 委托/成交全量查询的最小间隔：登录后补齐一次，之后靠推送增量，
/// 避免每轮轮询都重查把账户/持仓查询挤在队列后面。
const SLOW_QUERY_MS: u64 = 60_000;

/// 登录请求发出后多久没有结果就重发（柜台偶尔不回登录应答）。
const LOGIN_SILENCE_MS: u64 = 10_000;

/// 结算确认请求发出后多久没有应答就重发。
const SETTLE_SILENCE_MS: u64 = 8_000;

fn now_ms() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(feature = "ctp")]
fn lock<T>(m: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// CTP 委托状态 → 领域状态。
fn status_from_ctp(status: i8, traded: i32) -> OrderStatus {
    match status as u8 {
        b'0' => OrderStatus::Filled,
        b'1' | b'2' => OrderStatus::PartiallyFilled,
        b'3' => {
            if traded > 0 {
                OrderStatus::PartiallyFilled
            } else {
                OrderStatus::Accepted
            }
        }
        b'5' => OrderStatus::Canceled,
        b'a' => OrderStatus::Unknown,
        _ => {
            if traded > 0 {
                OrderStatus::PartiallyFilled
            } else {
                OrderStatus::Submitted
            }
        }
    }
}

/// Direction → CTP。
fn direction_to_ctp(d: Direction) -> i8 {
    match d {
        Direction::Buy => b'0' as i8,
        Direction::Sell => b'1' as i8,
    }
}

/// CTP → Direction。
fn direction_from_ctp(v: i8) -> Direction {
    if v as u8 == b'1' {
        Direction::Sell
    } else {
        Direction::Buy
    }
}

/// Offset → CTP。
fn offset_to_ctp(o: Offset) -> i8 {
    match o {
        Offset::Open => b'0' as i8,
        Offset::Close => b'1' as i8,
        Offset::CloseToday => b'3' as i8,
        Offset::CloseYesterday => b'4' as i8,
    }
}

/// CTP → Offset。
fn offset_from_ctp(v: i8) -> Offset {
    match v as u8 {
        b'3' => Offset::CloseToday,
        b'4' => Offset::CloseYesterday,
        b'1' => Offset::Close,
        _ => Offset::Open,
    }
}

/// OrderType → CTP 报单类型。
///
/// 条件单（Stop/StopLimit）在引擎层已拦截并改为本地触发；FAK/FOK 用
/// 「限价 + IOC 时间/数量条件」表达（见 [`ioc_flags`]），价格类型仍是限价。
fn price_type_to_ctp(t: OrderType) -> i8 {
    match t {
        OrderType::Market => b'1' as i8,
        OrderType::Limit | OrderType::StopLimit | OrderType::FAK | OrderType::FOK => b'2' as i8,
        OrderType::Stop => b'2' as i8,
    }
}

/// FAK/FOK → CTP 的 `(IOC, FOK)` 标志。
///
/// CTP 的 IOC 语义不在 `OrderPriceType` 里，而由
/// `TimeCondition=IOC` + `VolumeCondition` 组合表达：
/// - FAK：立即成交剩余撤销 → IOC + AV；
/// - FOK：全部成交否则撤销 → IOC + CV（`MinVolume = 委托量`）。
fn ioc_flags(t: OrderType) -> (i8, i8) {
    match t {
        OrderType::FAK => (1, 0),
        OrderType::FOK => (1, 1),
        _ => (0, 0),
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct OrderRefState {
    trading_day: String,
    next: u32,
}

/// 分配下一个 `OrderRef`（12 位定宽数字），并把计数落盘。
///
/// 交易日切换时自动从 1 重新开始。
///
/// 并发与一致性（桌面端与 CLI/脚本可能同时下单）：
/// - 对 `<文件>.lock` 加跨进程排他锁，读-改-写全程持锁；
/// - 落盘走「临时文件 + `sync_all` + rename」，进程被杀也不会留下半截 JSON；
/// - 文件损坏时**不归零**：归零会与柜台当日已用过的序号撞号，因此复制一份
///   备份、**保留原文件**并返回 [`GatewayError::Config`]；只要原件还在，后续
///   每次分配都会继续报错，直到人工按柜台已用序号重建该文件。
fn allocate_order_ref(path: &Path, trading_day: &str) -> GatewayResult<String> {
    if let Some(dir) = path.parent() {
        if !dir.as_os_str().is_empty() {
            std::fs::create_dir_all(dir)?;
        }
    }
    // 锁文件与数据文件分开：数据文件每次都被 rename 替换，锁必须挂在稳定路径上。
    let lock = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(sibling(path, ".lock"))?;
    lock.lock_exclusive()?;

    let mut state = match std::fs::read(path) {
        Ok(bytes) => match serde_json::from_slice::<OrderRefState>(&bytes) {
            Ok(state) => state,
            Err(e) => {
                let stamp = chrono::Local::now().format("%Y%m%d%H%M%S");
                let backup = sibling(path, &format!(".corrupt.{stamp}"));
                // 只复制不移走：原件保留才能让下一次分配继续报错，
                // 否则订单重试会读到「文件不存在」而静默地从 1 重新开始。
                std::fs::copy(path, &backup)?;
                return Err(GatewayError::Config(format!(
                    "OrderRef 文件内容损坏（{e}）：已备份为 {}，原文件保留；请按柜台当日已用序号重建该文件后再下单，直接归零会撞号",
                    backup.display()
                )));
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => OrderRefState {
            trading_day: trading_day.to_string(),
            next: 1,
        },
        Err(e) => return Err(GatewayError::Io(e)),
    };
    if state.trading_day != trading_day {
        state.trading_day = trading_day.to_string();
        state.next = 1;
    }
    let current = state.next;
    state.next = state
        .next
        .checked_add(1)
        .ok_or(GatewayError::OrderRefExhausted)?;

    // 原子写：先写同目录临时文件并 fsync，再 rename 覆盖；任何时刻磁盘上都是完整 JSON。
    let tmp = sibling(path, ".tmp");
    {
        let mut file = File::create(&tmp)?;
        file.write_all(&serde_json::to_vec_pretty(&state)?)?;
        file.sync_all()?;
    }
    std::fs::rename(&tmp, path)?;
    drop(lock);
    Ok(format!("{current:012}"))
}

/// 同级路径追加后缀：`order_ref.json` + `.lock` → `order_ref.json.lock`。
fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ctp_status_mapping() {
        assert_eq!(status_from_ctp(b'0' as i8, 3), OrderStatus::Filled);
        assert_eq!(status_from_ctp(b'1' as i8, 1), OrderStatus::PartiallyFilled);
        assert_eq!(status_from_ctp(b'3' as i8, 0), OrderStatus::Accepted);
        assert_eq!(status_from_ctp(b'3' as i8, 2), OrderStatus::PartiallyFilled);
        assert_eq!(status_from_ctp(b'5' as i8, 1), OrderStatus::Canceled);
        assert_eq!(status_from_ctp(b'a' as i8, 0), OrderStatus::Unknown);
    }

    #[test]
    fn direction_and_offset_roundtrip() {
        for d in [Direction::Buy, Direction::Sell] {
            assert_eq!(direction_from_ctp(direction_to_ctp(d)), d);
        }
        for o in [
            Offset::Open,
            Offset::Close,
            Offset::CloseToday,
            Offset::CloseYesterday,
        ] {
            assert_eq!(offset_from_ctp(offset_to_ctp(o)), o);
        }
        assert_eq!(price_type_to_ctp(OrderType::Market), b'1' as i8);
        assert_eq!(price_type_to_ctp(OrderType::Limit), b'2' as i8);
        assert_eq!(ioc_flags(OrderType::FAK), (1, 0), "FAK 仅 IOC，不限量");
        assert_eq!(ioc_flags(OrderType::FOK), (1, 1), "FOK = IOC + CV");
        assert_eq!(ioc_flags(OrderType::Limit), (0, 0));
        assert_eq!(ioc_flags(OrderType::Market), (0, 0));
    }

    #[test]
    fn order_ref_is_fixed_width_and_persistent() {
        let dir = std::env::temp_dir().join(format!("yixin-td-{}", now_ms()));
        let path = dir.join("order_ref.json");
        let a = allocate_order_ref(&path, "20261113").unwrap();
        let b = allocate_order_ref(&path, "20261113").unwrap();
        assert_eq!(a, "000000000001");
        assert_eq!(b, "000000000002");
        assert_eq!(a.len(), 12);
        // 换交易日重置
        let c = allocate_order_ref(&path, "20261116").unwrap();
        assert_eq!(c, "000000000001");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_order_ref_file_is_backed_up_not_reset() {
        let dir = std::env::temp_dir().join(format!("yixin-td-corrupt-{}", now_ms()));
        let path = dir.join("order_ref.json");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&path, b"{ not json").unwrap();

        let err = allocate_order_ref(&path, "20261113").unwrap_err();
        assert!(
            matches!(err, GatewayError::Config(_)),
            "损坏必须报错，不能从 1 重来：{err}"
        );
        assert!(path.exists(), "损坏文件必须保留，否则下次分配会静默归零");
        // 订单重试也不能绕过：只要原件还在，每次分配都要继续报错。
        let retry = allocate_order_ref(&path, "20261113").unwrap_err();
        assert!(
            matches!(retry, GatewayError::Config(_)),
            "重试仍应报错：{retry}"
        );
        let backups = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().contains(".corrupt."))
            .count();
        // 每次报错都会留一份备份；同一秒内重名会被覆盖，跨秒则各自一份。
        assert!(backups >= 1, "应留下损坏备份，实际 {backups} 份");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn concurrent_allocation_never_reuses_order_ref() {
        let dir = std::env::temp_dir().join(format!("yixin-td-concurrent-{}", now_ms()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = Arc::new(dir.join("order_ref.json"));
        let handles: Vec<_> = (0..4)
            .map(|_| {
                let path = path.clone();
                std::thread::spawn(move || {
                    (0..10)
                        .map(|_| allocate_order_ref(&path, "20261113").unwrap())
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        let mut refs: Vec<String> = handles
            .into_iter()
            .flat_map(|h| h.join().unwrap())
            .collect();
        assert_eq!(refs.len(), 40);
        refs.sort();
        refs.dedup();
        assert_eq!(refs.len(), 40, "并发分配出现重复 OrderRef");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn query_slot_merges_triggers_and_times_out() {
        let mut slot = QrySlot::default();
        assert!(slot.begin(1_000));
        assert!(!slot.begin(1_100));
        assert!(slot.finish(), "在途期间触发过，应答后要补发");
        assert!(slot.begin(1_200));
        assert!(!slot.finish());
        assert!(slot.begin(1_300));
        assert!(!slot.begin(1_300 + QUERY_TIMEOUT_MS - 1));
        assert!(slot.begin(1_300 + QUERY_TIMEOUT_MS), "超时后允许重发");
    }

    #[cfg(not(feature = "ctp"))]
    #[test]
    fn without_feature_calls_are_disabled() {
        let (gw, _rx) = TdGateway::new(
            CtpTdConfig::default(),
            Arc::new(NoSpecs),
            TradingCalendar::default(),
        );
        assert!(matches!(gw.start(), Err(GatewayError::FeatureDisabled)));
        assert!(!gw.snapshot().is_trading_enabled());
        assert!(matches!(
            gw.place_order(OrderRequest::market(
                "SHFE.rb".parse().unwrap(),
                Direction::Buy,
                Offset::Open,
                1
            )),
            Err(RouterError::NotConnected)
        ));
    }

    struct NoSpecs;

    impl SpecSource for NoSpecs {
        fn spec(&self, _id: &InstrumentId) -> Option<yixin_core::InstrumentSpec> {
            None
        }
    }
}
