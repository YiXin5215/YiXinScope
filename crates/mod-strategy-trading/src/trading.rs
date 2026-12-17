//! 交易服务：把 [`LiveEngine`] 和「模拟撮合 / CTP 网关」组装成可被 UI 驱动的对象。
//!
//! - `paper`：内置 [`SimRouter`]，行情靠 `feed_bar` 驱动，适合联调与演示；
//! - `ctp`：交易回报从 `Receiver<Event>` 进来，行情从 `Receiver<Tick>` 进来，
//!   由调用方（Tauri 后台线程或 CLI）送进 [`TradingService::on_event`]。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use chrono::NaiveDate;
use crossbeam_channel::Receiver;
use yixin_core::{
    Bar, Event, InstrumentId, OrderId, OrderRequest, OrderRouter, OrderStatus, Position, Side,
    Tick, Trade, TradingCalendar,
};
use yixin_data::InstrumentSpecs;
use yixin_scope_engine::{
    AlgoRequest, BatchCancelReport, CancelScope, LiveConfig, LiveEngine, LiveSnapshot, SimRouter,
    StopLevels, StrategyInstanceView, StrategySlot,
};
use yixin_scope_gateway_ctp::{CtpTdConfig, TdGateway, TdGatewayApi, TdInstrument, TdSnapshot};
use yixin_strategy::Strategy;

use crate::compliance::{ComplianceEntry, ComplianceJournal, ComplianceKind};
use crate::journal::TradeJournal;
use crate::order_journal::OrderJournal;
use crate::position_store::{PositionStore, StoredPositionSnapshot};
use crate::reconcile::{ReconcileReport, reconcile};
use yixin_scope_app::dto::StrategyInstanceSpec;
use yixin_scope_app::error::{AppError, AppResult};
use yixin_scope_app::modules::StrategyFactoryRegistry;

use crate::strategy_factory::default_registry;

/// 资金/持仓主动查询周期。查询本身受网关 `QueryGate` 限流保护。
const QUERY_INTERVAL: Duration = Duration::from_secs(5);

/// 交易会话类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TradingMode {
    /// 内存撮合，行情由回放驱动。
    Paper,
    /// CTP 柜台，资金与持仓以柜台回报为准。
    Ctp,
}

impl TradingMode {
    pub fn as_str(self) -> &'static str {
        match self {
            TradingMode::Paper => "paper",
            TradingMode::Ctp => "ctp",
        }
    }
}

/// 统一成交视图：CTP 模式下以柜台流水（真实 `TradeID`，重连去重、含重启前
/// 成交）为展示来源；本地按 `filled_qty` 增量合成的流水仅在柜台尚无回报时兜底
/// （模拟盘永远走本地合成）。
fn unify_trades(live: &mut LiveSnapshot, trades: Vec<Trade>) {
    if trades.is_empty() {
        return;
    }
    live.trade_count = trades.len();
    live.trades = trades;
}

/// 给成交补组合标签：成交里 `combo` 为空的，按 `order_id` 从本地订单反查。
///
/// 柜台回报与撮合引擎的成交流水构造点拿不到组合上下文（`apply_fill` 只收
/// order_id），在快照收口统一回填——本地组账本据此归集，无需改动各成交源头。
fn backfill_trade_combo(live: &mut LiveSnapshot) {
    if live.orders.is_empty() || live.trades.is_empty() {
        return;
    }
    for trade in &mut live.trades {
        if trade.combo.is_some() {
            continue;
        }
        if let Some(order) = live.orders.iter().find(|o| o.id == trade.order_id) {
            trade.combo = order.request.combo.clone();
        }
    }
}

/// 增量游标：一张按时间升序的列表，避免同一项重复写盘。
///
/// `seen` 走快速路径（列表只增不减）；列表被裁剪（超过保留上限）时长度会
/// 变小，此时按 `last_ts` 重新定位，宁可重写一条也不漏。
#[derive(Default)]
struct TailCursor {
    seen: usize,
    last_ts: Option<chrono::NaiveDateTime>,
}

impl TailCursor {
    /// 返回本次需要写入的起始下标，并推进游标。
    fn advance<T>(&mut self, items: &[T], ts_of: impl Fn(&T) -> chrono::NaiveDateTime) -> usize {
        let start = if items.len() >= self.seen {
            self.seen
        } else {
            items
                .iter()
                .position(|x| Some(ts_of(x)) > self.last_ts)
                .unwrap_or(0)
        };
        self.seen = items.len();
        if let Some(ts) = items.last().map(|x| ts_of(x)) {
            self.last_ts = Some(ts);
        }
        start
    }
}

/// 合规日志的增量游标集合。
#[derive(Default)]
struct ComplianceCursor {
    alerts: TailCursor,
    conn_events: TailCursor,
    /// 上次写盘的熔断原因；`None` 表示未熔断。
    halt_reason: Option<String>,
    /// 上次写盘的拒单原因（成功下单后 `last_reject` 会清空，这里不清）。
    last_reject: Option<String>,
    /// 已写盘的柜台拒单号。
    rejected_orders: HashSet<OrderId>,
    /// 上次写盘的笔数统计（报单, 撤单）。
    stats_mark: Option<(u32, u32)>,
    /// 上次写笔数统计的时间：限频，避免快照轮询写满日志。
    stats_ts: Option<chrono::NaiveDateTime>,
}

/// 枚举转 snake_case 字符串（与前端类型同一套命名），用作合规日志的 code。
fn snake<T: serde::Serialize>(value: &T) -> Option<String> {
    serde_json::to_value(value)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
}

pub struct TradingService {
    engine: Mutex<LiveEngine>,
    gateway: Option<Arc<dyn TdGatewayApi>>,
    mode: TradingMode,
    account_name: Option<String>,
    /// 成交流水落盘（仅 CTP），按账户目录 + 交易日 JSONL。
    journal: Option<Mutex<TradeJournal>>,
    /// 委托流水落盘：订单状态每次迁移写一行，便于事后审计。
    order_journal: Option<Mutex<OrderJournal>>,
    /// 上次主动查询时间（仅 CTP）：控制 [`QUERY_INTERVAL`] 周期查询。
    last_query: Mutex<Option<Instant>>,
    /// 持仓快照落盘；未配置时只保存在内存。
    position_store: Option<PositionStore>,
    /// 上次落盘的交易日与持仓，避免快照轮询重复写盘。
    last_saved: Mutex<Option<(Option<NaiveDate>, Vec<Position>)>>,
    /// 事件处理发生过 panic：记录原因，持续暂停开仓直到会话重启。
    panic_halt: Mutex<Option<String>>,
    /// 会话订阅的合约清单：创建实例时校验，避免实例收不到行情。
    subscribed: Vec<InstrumentId>,
    /// 实例配置镜像：实例号 → 配置，供持久化与热加载。
    instance_specs: Mutex<Vec<(u64, StrategyInstanceSpec)>>,
    /// 合规日志：风控拦截、柜台拒单、连接事件按日 JSONL 落盘。
    compliance: Option<Mutex<ComplianceJournal>>,
    /// 合规日志增量游标（与 `compliance` 成对使用）。
    compliance_cursor: Mutex<ComplianceCursor>,
    /// 风控告警 webhook 外发（未配置时为 None）。
    notify: Option<yixin_scope_app::notify::WebhookNotifier>,
    /// 告警外发增量游标：同一告警只外发一次，与合规日志游标互不影响。
    notify_cursor: Mutex<TailCursor>,
    /// 策略工厂注册表：实例展示名与壳层构建策略共用。
    registry: Arc<StrategyFactoryRegistry>,
}

/// panic 防护边界：把引擎/策略代码的 panic 转成普通错误返回，
/// 避免事件泵线程被连带打死、交易会话无人值守继续跑。
/// 账户流水目录：与 `order_ref.json` 同级，目录名取账户名并去掉路径分隔符。
///
/// 本地实盘与远程节点共用同一规则，同一账户换部署方式不会分裂出两个目录。
fn journal_dir_for(order_ref_file: &Path, account_name: &str) -> PathBuf {
    let dir_name: String = account_name
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | ':') {
                '_'
            } else {
                c
            }
        })
        .collect();
    order_ref_file
        .parent()
        .map(|p| p.join(&dir_name))
        .unwrap_or_else(|| PathBuf::from(dir_name))
}

fn guarded<T, F: FnOnce() -> AppResult<T>>(name: &str, f: F) -> AppResult<T> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(r) => r,
        Err(payload) => {
            let msg = panic_message(payload.as_ref());
            tracing::error!(target = name, %msg, "引擎 panic 已被捕获，本事件丢弃");
            Err(AppError::EnginePanic(msg))
        }
    }
}

fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "未知 panic".into()
    }
}

impl TradingService {
    fn lock(&self) -> MutexGuard<'_, LiveEngine> {
        self.engine.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 模拟盘：内存撮合，行情由调用方喂入。
    ///
    /// 会话不预置策略：策略实例由 UI 在会话启动后手动添加（与 vnpy 同构）。
    pub fn paper(config: LiveConfig, specs: Arc<InstrumentSpecs>) -> AppResult<Self> {
        let sim = Arc::new(SimRouter::new(config.slippage_ticks));
        let router: Arc<dyn OrderRouter> = sim.clone();
        let mut engine = LiveEngine::empty(config, specs, router).with_sim(sim);
        guarded("initialize", || Ok(engine.initialize()?))?;
        Ok(TradingService {
            engine: Mutex::new(engine),
            gateway: None,
            mode: TradingMode::Paper,
            account_name: None,
            journal: None,
            order_journal: None,
            last_query: Mutex::new(None),
            position_store: None,
            last_saved: Mutex::new(None),
            panic_halt: Mutex::new(None),
            subscribed: Vec::new(),
            instance_specs: Mutex::new(Vec::new()),
            compliance: None,
            compliance_cursor: Mutex::new(ComplianceCursor::default()),
            notify: None,
            notify_cursor: Mutex::new(TailCursor::default()),
            registry: Arc::new(default_registry()),
        })
    }

    /// CTP 实盘/SimNow：返回事件接收端，调用方需要循环送入 [`Self::on_event`]。
    ///
    /// 会话不预置策略：策略实例由 UI 在会话启动后手动添加。
    pub fn ctp(
        mut live: LiveConfig,
        specs: Arc<InstrumentSpecs>,
        td_config: CtpTdConfig,
        account_name: impl Into<String>,
    ) -> AppResult<(Self, Receiver<Event>)> {
        let account_name = account_name.into();
        // 流水目录：与 order_ref.json 同级的 `data/orders/<账户>/`。
        let journal_dir = journal_dir_for(&td_config.order_ref_file, &account_name);
        // 本地条件单与流水同账户目录：进程重启后按同一交易日恢复，
        // 避免无人值守时止损单随进程消失而留下裸仓。
        live.conditional_file = Some(journal_dir.join("conditional.json"));
        // 算法单同一模式：进程重启后按同一交易日恢复父单进度。
        live.algo_file = Some(journal_dir.join("algos.json"));
        let calendar = live.calendar.clone();
        let (gateway, events) = TdGateway::new(td_config, specs.clone(), calendar);
        let gateway: Arc<dyn TdGatewayApi> = Arc::new(gateway);
        let router: Arc<dyn OrderRouter> = yixin_scope_gateway_ctp::gateway_router(gateway.clone());
        let mut engine = LiveEngine::empty(live, specs, router);
        guarded("initialize", || Ok(engine.initialize()?))?;
        Ok((
            TradingService {
                engine: Mutex::new(engine),
                gateway: Some(gateway),
                mode: TradingMode::Ctp,
                account_name: Some(account_name),
                journal: Some(Mutex::new(TradeJournal::new(journal_dir.clone()))),
                // 委托流水与成交流水同账户目录下的 `journal/` 子目录。
                order_journal: Some(Mutex::new(OrderJournal::new(journal_dir.join("journal")))),
                last_query: Mutex::new(None),
                position_store: None,
                last_saved: Mutex::new(None),
                panic_halt: Mutex::new(None),
                subscribed: Vec::new(),
                instance_specs: Mutex::new(Vec::new()),
                compliance: None,
                compliance_cursor: Mutex::new(ComplianceCursor::default()),
                notify: None,
                notify_cursor: Mutex::new(TailCursor::default()),
                registry: Arc::new(default_registry()),
            },
            events,
        ))
    }

    /// 远程节点网关：网关跑在另一台机器上，本进程只保留策略、风控与账本。
    ///
    /// 与 [`Self::ctp`] 的差别只在网关来源：委托回报由远端事件流回放，
    /// 流水与合规日志仍落主控本地，审计视图与本地实盘一致。
    ///
    /// `order_ref_file` 与本地实盘同源，流水目录按同一规则派生，
    /// 保证同一账户在本地与远程两种部署下写进同一个目录。
    pub fn remote(
        mut live: LiveConfig,
        specs: Arc<InstrumentSpecs>,
        gateway: Arc<dyn TdGatewayApi>,
        account_name: impl Into<String>,
        order_ref_file: PathBuf,
    ) -> AppResult<Self> {
        let account_name = account_name.into();
        let journal_dir = journal_dir_for(&order_ref_file, &account_name);
        live.conditional_file = Some(journal_dir.join("conditional.json"));
        live.algo_file = Some(journal_dir.join("algos.json"));
        let router: Arc<dyn OrderRouter> = yixin_scope_gateway_ctp::gateway_router(gateway.clone());
        let mut engine = LiveEngine::empty(live, specs, router);
        guarded("initialize", || Ok(engine.initialize()?))?;
        Ok(TradingService {
            engine: Mutex::new(engine),
            gateway: Some(gateway),
            mode: TradingMode::Ctp,
            account_name: Some(account_name),
            journal: Some(Mutex::new(TradeJournal::new(journal_dir.clone()))),
            order_journal: Some(Mutex::new(OrderJournal::new(journal_dir.join("journal")))),
            last_query: Mutex::new(None),
            position_store: None,
            last_saved: Mutex::new(None),
            panic_halt: Mutex::new(None),
            subscribed: Vec::new(),
            instance_specs: Mutex::new(Vec::new()),
            compliance: None,
            compliance_cursor: Mutex::new(ComplianceCursor::default()),
            notify: None,
            notify_cursor: Mutex::new(TailCursor::default()),
            registry: Arc::new(default_registry()),
        })
    }

    /// 绑定持仓快照存储（桌面端在启动会话时注入）。
    pub fn with_position_store(mut self, store: PositionStore) -> Self {
        self.position_store = Some(store);
        self
    }

    /// 记录会话订阅的合约清单；创建实例时用它校验行情可达性。
    pub fn with_subscribed(mut self, instruments: Vec<InstrumentId>) -> Self {
        self.subscribed = instruments;
        self
    }

    /// 注入完整策略工厂注册表（壳层在启动会话时传入）。
    pub fn with_registry(mut self, registry: Arc<StrategyFactoryRegistry>) -> Self {
        self.registry = registry;
        self
    }

    /* --------------------- 策略实例管理 --------------------- */

    /// 添加策略实例：订阅校验通过后入引擎，返回实例视图。
    ///
    /// 实例合约必须已在会话订阅清单内，否则该实例永远收不到行情。
    pub fn add_instance(
        &self,
        spec: StrategyInstanceSpec,
        specs: Arc<InstrumentSpecs>,
        strategy: Box<dyn Strategy>,
    ) -> AppResult<StrategyInstanceView> {
        for inst in &spec.instruments {
            // 请求侧用 "SHFE.rb2601" 展示写法，订阅清单是 InstrumentId；
            // 先解析归一，比较才不会因书写形式而误判。
            let parsed: InstrumentId = match inst.parse() {
                Ok(id) => id,
                Err(_) => {
                    return Err(AppError::Invalid(format!("实例合约 {inst} 非法")));
                }
            };
            if !self.subscribed.is_empty() && !self.subscribed.contains(&parsed) {
                return Err(AppError::Invalid(format!(
                    "合约 {inst} 不在本次会话的订阅清单内（清单 = 主合约 + 自选 + 已保存实例，启动时生成）；先把该合约加入自选后重启会话再添加实例"
                )));
            }
        }
        let subscribed: Vec<InstrumentId> = spec
            .instruments
            .iter()
            .filter_map(|inst| inst.parse::<InstrumentId>().ok())
            .collect();
        let slot = StrategySlot::new(
            spec.name.clone(),
            self.registry.describe(&spec.strategy),
            spec.enabled,
            strategy,
            specs,
        )
        // 实例只接收自身合约的行情：多标的会话里否则会读到别家标的价格。
        .with_instruments(subscribed);
        let id = self.lock().add_slot(slot)?;
        self.instance_specs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((id, spec));
        Ok(self
            .instance_views()
            .into_iter()
            .find(|v| v.id == id)
            .expect("刚加入的实例必有视图"))
    }

    /// 移除实例：引擎摘除并同步镜像配置。
    pub fn remove_instance(&self, id: u64) -> AppResult<()> {
        self.lock().remove_slot(id)?;
        self.instance_specs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|(slot_id, _)| *slot_id != id);
        Ok(())
    }

    /// 启停实例：禁用后不再接收事件，已有持仓/挂单保持不变。
    pub fn set_instance_enabled(&self, id: u64, enabled: bool) -> AppResult<()> {
        self.lock().set_slot_enabled(id, enabled)?;
        let mut specs = self
            .instance_specs
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = specs.iter_mut().find(|(slot_id, _)| *slot_id == id) {
            entry.1.enabled = enabled;
        }
        Ok(())
    }

    /// 热加载实例策略：新策略全新初始化，失败时保留旧策略。
    pub fn reload_instance(
        &self,
        id: u64,
        strategy: Box<dyn Strategy>,
        desc: impl Into<String>,
    ) -> AppResult<StrategyInstanceView> {
        self.lock().reload_slot(id, strategy, desc)?;
        // 引擎热加载会把实例置为启用，镜像配置跟着同步，避免持久化里残留停用状态。
        let mut specs = self
            .instance_specs
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = specs.iter_mut().find(|(slot_id, _)| *slot_id == id) {
            entry.1.enabled = true;
        }
        drop(specs);
        Ok(self
            .instance_views()
            .into_iter()
            .find(|v| v.id == id)
            .expect("热加载前实例必已存在"))
    }

    /// 实例状态与实时绩效视图。
    pub fn instance_views(&self) -> Vec<StrategyInstanceView> {
        self.lock().strategy_instance_views()
    }

    /// 实例配置列表（持久化用）。
    pub fn instance_specs(&self) -> Vec<StrategyInstanceSpec> {
        self.instance_specs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(_, spec)| spec.clone())
            .collect()
    }

    /// 查找实例配置（热加载用）。
    pub fn instance_spec(&self, id: u64) -> Option<StrategyInstanceSpec> {
        self.instance_specs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|(slot_id, _)| *slot_id == id)
            .map(|(_, spec)| spec.clone())
    }

    /// 写回实例配置镜像（参数编辑并热加载后持久化用）。
    ///
    /// 只能替换已存在的实例；调用方须已确认热加载成功，否则镜像会与
    /// 引擎实际运行的策略不一致。
    pub fn update_instance_spec(&self, id: u64, mut spec: StrategyInstanceSpec) -> AppResult<()> {
        spec.enabled = true;
        let mut specs = self
            .instance_specs
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let Some(entry) = specs.iter_mut().find(|(slot_id, _)| *slot_id == id) else {
            return Err(AppError::Invalid(format!("策略实例 #{id} 不存在")));
        };
        entry.1 = spec;
        Ok(())
    }

    /// 绑定委托流水目录：委托状态迁移会写入 `<dir>/<YYYYMMDD>.jsonl`。
    /// 模拟盘与实盘都需要——模拟盘是策略联调的唯一重放依据。
    pub fn with_order_journal(mut self, dir: impl Into<std::path::PathBuf>) -> Self {
        self.order_journal = Some(Mutex::new(OrderJournal::new(dir)));
        self
    }

    /// 绑定合规日志目录：风控拦截、柜台拒单、连接事件按日 JSONL 落盘。
    ///
    /// 与 `logs/yixin-scope.log.*` 的分工：后者给人看，这里给监管/柜台取证。
    pub fn with_compliance(mut self, dir: impl Into<std::path::PathBuf>) -> Self {
        self.compliance = Some(Mutex::new(ComplianceJournal::new(dir)));
        self
    }

    /// 绑定风控告警 webhook 外发（配置关闭时保持 None）。
    pub fn with_notify(
        mut self,
        config: &yixin_scope_app::config::NotifyConfig,
        account: &str,
    ) -> Self {
        self.notify = yixin_scope_app::notify::WebhookNotifier::new(config, account);
        self
    }

    /// 把自上次快照以来新出现的告警投递到 webhook。
    ///
    /// 独立游标 + 非阻塞队列：`snapshot()` 可能在事件泵线程上被调用，
    /// 这里绝不做网络 I/O，也不因外发队列满而阻塞。
    fn dispatch_notifications(&self, live: &LiveSnapshot) {
        let Some(notifier) = &self.notify else {
            return;
        };
        let mut cursor = self.notify_cursor.lock().unwrap_or_else(|e| e.into_inner());
        let start = cursor.advance(&live.alerts, |a| a.ts);
        for alert in &live.alerts[start..] {
            notifier.dispatch(alert);
        }
    }

    pub fn mode(&self) -> TradingMode {
        self.mode
    }

    pub fn account_name(&self) -> Option<&str> {
        self.account_name.as_deref()
    }

    /// 启动 CTP 网关（认证/登录/结算确认在回调线程内自动完成）。
    pub fn start_gateway(&self) -> AppResult<()> {
        match &self.gateway {
            Some(gw) => gw
                .start()
                .map_err(|e| AppError::External(format!("网关启动失败: {e}"))),
            None => Err(AppError::Config("模拟盘没有网关可启动".into())),
        }
    }

    /// 停止 CTP 网关；模拟盘为空操作。
    pub fn stop_gateway(&self) {
        if let Some(gw) = &self.gateway {
            gw.stop();
        }
    }

    /// 把柜台资金与持仓同步进本地账户簿（仅 CTP 登录后生效）。
    /// 连接非 `Ready` 时不做账本同步，改为暂停开仓（`HaltSource::External`）；
    /// 恢复到 `Ready` 后自动解除该熔断，柜台口径重新覆盖本地账本。
    ///
    /// 同时按 [`QUERY_INTERVAL`] 周期主动查询柜台：柜台只在登录/成交时推送
    /// 资金/持仓，长时间不查询会让本地账本停留在旧数据（假在线）。
    /// 若超过 [`yixin_scope_gateway_ctp::health::QUERY_STALE_SECS`] 没有查询成功
    /// 回报，同样暂停开仓，直到查询恢复。
    pub fn sync_gateway(&self) -> AppResult<()> {
        let Some(gw) = &self.gateway else {
            return Ok(());
        };
        let snap = gw.snapshot();
        // 成交先落盘：柜台重连会重推当日成交，由 TradeID 去重。
        if let Some(journal) = &self.journal {
            let mut j = journal.lock().unwrap_or_else(|e| e.into_inner());
            for trade in &snap.fills {
                if let Err(e) = j.record(trade) {
                    tracing::warn!(error = %e, "成交流水落盘失败");
                    break;
                }
            }
        }
        // 周期性主动查询（仅 Ready）：受网关 QueryGate 限流保护。
        if snap.health.state.is_ready() {
            let due = {
                let mut last = self.last_query.lock().unwrap_or_else(|e| e.into_inner());
                let due = last.map_or(true, |t| t.elapsed() >= QUERY_INTERVAL);
                if due {
                    *last = Some(Instant::now());
                }
                due
            };
            if due {
                if let Err(e) = gw.refresh() {
                    tracing::warn!(error = %e, "周期性柜台查询失败");
                }
            }
        }
        let mut engine = self.lock();
        // Ready 但查询超时属于「假在线」：连接还在、数据已停更，暂停开仓。
        let reason = if snap
            .health
            .query_stale_at(chrono::Local::now().naive_local())
        {
            Some("资金/持仓查询超时，柜台数据可能过期，暂停开仓".to_string())
        } else {
            snap.health.halt_reason()
        };
        // panic 熔断优先级最高：不随柜台状态恢复而解除。
        let reason = self
            .panic_halt
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .or(reason);
        engine.set_gateway_halt(reason);
        // 柜台已重建路由的委托（含重启前挂单）同步给本地账本，止盈止损才能看到在途平仓单。
        engine.adopt_gateway_orders(&snap.orders);
        if snap.health.state.is_ready() && snap.account.equity.cents() > 0 {
            engine.sync_gateway_account(snap.account, snap.positions);
        }
        Ok(())
    }

    pub fn feed_bar(&self, bar: Bar) -> AppResult<()> {
        self.on_event(Event::Bar(bar))
    }

    pub fn feed_tick(&self, tick: Tick) -> AppResult<()> {
        self.on_event(Event::Tick(tick))
    }

    pub fn on_event(&self, event: Event) -> AppResult<()> {
        let r = guarded("on_event", || Ok(self.lock().on_event(event)?));
        if let Err(AppError::EnginePanic(_)) = &r {
            // panic 意味着引擎状态可能不一致：持续暂停开仓（平仓仍放行），
            // 直到会话重启。原因经 `sync_gateway` 合并进熔断理由，不会被覆盖。
            let reason = "引擎异常（panic），已暂停开仓，请重启交易会话".to_string();
            *self.panic_halt.lock().unwrap_or_else(|e| e.into_inner()) = Some(reason.clone());
            self.lock().set_gateway_halt(Some(reason));
            // 账本可能只改了一半：立刻用柜台快照对齐资金与持仓，
            // 避免后续平仓单按不一致的本地账本计算手数。
            if let Err(e) = self.sync_gateway() {
                tracing::warn!(error = %e, "引擎 panic 后按柜台快照对齐失败");
            }
        }
        r
    }

    pub fn place(&self, req: OrderRequest) -> AppResult<Option<OrderId>> {
        guarded("place", || Ok(self.lock().place(req)?))
    }

    pub fn cancel(&self, id: OrderId) -> AppResult<()> {
        guarded("cancel", || Ok(self.lock().cancel(id)?))
    }

    /// 改价：活动限价单撤单重发（返回新单号），本地条件单直接改触发价。
    pub fn modify(
        &self,
        id: OrderId,
        price: yixin_core::Price,
    ) -> AppResult<Option<OrderId>> {
        Ok(self.lock().modify(id, price)?)
    }

    /// 人工急停：停止开仓并撤掉全部活动委托，不结束会话。
    /// 返回 `(成功撤单数, 失败撤单数)`。
    pub fn emergency_stop(&self, reason: Option<String>) -> AppResult<(usize, usize)> {
        let reason = reason
            .map(|r| r.trim().to_string())
            .filter(|r| !r.is_empty())
            .unwrap_or_else(|| "手动急停".into());
        tracing::warn!(%reason, "触发人工急停");
        Ok(self.lock().emergency_stop(reason))
    }

    /// 解除人工急停；其余来源的熔断由各自监控路径重新判定。
    pub fn resume_trading(&self) -> AppResult<bool> {
        Ok(self.lock().resume_manual_halt())
    }

    /// 创建本地算法单（TWAP / POV），返回父单号。
    pub fn spawn_algo(&self, req: AlgoRequest) -> AppResult<u64> {
        Ok(self.lock().spawn_algo(req)?)
    }

    /// 撤销算法单：撤掉全部活动子单。
    pub fn cancel_algo(&self, id: u64) -> AppResult<()> {
        Ok(self.lock().cancel_algo(id)?)
    }

    /// 恢复被风控/柜台拒绝后挂起的算法单。
    pub fn resume_algo(&self, id: u64) -> AppResult<()> {
        Ok(self.lock().resume_algo(id)?)
    }

    /// 批量撤单：全撤 / 按合约 / 按勾选，**不停开仓**（停开仓用 `emergency_stop`）。
    ///
    /// 结果汇总写一条合规日志，供监管测试「批量撤单」项取证。
    pub fn cancel_batch(&self, scope: CancelScope) -> AppResult<BatchCancelReport> {
        let label = match &scope {
            CancelScope::All => "全部活动委托".to_string(),
            CancelScope::Instrument(id) => format!("合约 {id}"),
            CancelScope::Selected(ids) => format!("勾选 {} 笔", ids.len()),
        };
        let report = self.lock().cancel_batch(scope);
        let halted = report
            .halted_by
            .as_deref()
            .map(|r| format!("；中止原因：{r}"))
            .unwrap_or_default();
        self.write_compliance(vec![ComplianceEntry {
            ts: chrono::Local::now().naive_local(),
            kind: ComplianceKind::BatchCancel,
            account: self.account_name.clone(),
            mode: self.mode.as_str().to_string(),
            instrument: None,
            code: None,
            source: Some("local_risk".into()),
            message: format!(
                "批量撤单（{label}）：已提交 {} 笔，失败 {} 笔，频控中止 {} 笔，未命中 {} 笔{halted}",
                report.submitted, report.failed, report.throttled, report.skipped
            ),
        }]);
        Ok(report)
    }

    /// 行情断流熔断：`Some` 暂停开仓，`None` 恢复。
    pub fn set_market_data_halt(&self, reason: Option<String>) {
        self.lock().set_market_data_halt(reason);
    }

    /// 当前持仓（CTP 会周期同步柜台口径）。
    pub fn positions(&self) -> Vec<Position> {
        self.lock().snapshot().positions
    }

    pub fn snapshot(&self) -> LiveSnapshot {
        let mut live = self.lock().snapshot();
        let remote = self.gateway.as_ref().map(|g| g.snapshot());
        if let Some(td) = &remote {
            unify_trades(&mut live, td.fills.clone());
        }
        backfill_trade_combo(&mut live);
        self.persist_positions(&live);
        self.persist_orders(&live);
        self.record_compliance(&live, remote.as_ref());
        self.dispatch_notifications(&live);
        live
    }

    /// 把自上次快照以来新出现的风控/柜台事件写入合规日志。
    ///
    /// 挂在 `snapshot()` 上：UI 每秒轮询与事件推送都会经过这里，游标保证
    /// 同一事件只写一次，且不改动引擎任何签名。
    fn record_compliance(&self, live: &LiveSnapshot, remote: Option<&TdSnapshot>) {
        if self.compliance.is_none() {
            return;
        }
        let account = self.account_name.clone();
        let mode = self.mode.as_str().to_string();
        let now = chrono::Local::now().naive_local();
        let mut entries: Vec<ComplianceEntry> = Vec::new();
        {
            let mut cursor = self
                .compliance_cursor
                .lock()
                .unwrap_or_else(|e| e.into_inner());

            // 1) 风控告警：账户级监控 + 报撤单笔数预警（同一列表，已在快照合并）。
            let start = cursor.alerts.advance(&live.alerts, |a| a.ts);
            for alert in &live.alerts[start..] {
                entries.push(ComplianceEntry {
                    ts: alert.ts,
                    // 重复指令单独归类，对应报告选测项「重复报单监测」。
                    kind: if alert.code == yixin_scope_risk::AlertCode::DuplicateOrderWarning {
                        ComplianceKind::DuplicateOrder
                    } else {
                        ComplianceKind::RiskWarn
                    },
                    account: account.clone(),
                    mode: mode.clone(),
                    instrument: None,
                    code: snake(&alert.code),
                    source: Some("local_risk".into()),
                    message: format!("[{:?}] {}", alert.level, alert.message),
                });
            }

            // 2) 熔断生效/解除：只记状态变化，不逐秒刷。
            if live.halt_reason != cursor.halt_reason {
                let (kind, message) = match &live.halt_reason {
                    Some(reason) => (ComplianceKind::HaltEngaged, format!("熔断生效：{reason}")),
                    None => (
                        ComplianceKind::HaltReleased,
                        format!(
                            "熔断解除（原：{}）",
                            cursor.halt_reason.as_deref().unwrap_or("-")
                        ),
                    ),
                };
                entries.push(ComplianceEntry {
                    ts: now,
                    kind,
                    account: account.clone(),
                    mode: mode.clone(),
                    instrument: None,
                    code: None,
                    source: Some("local_risk".into()),
                    message,
                });
                cursor.halt_reason = live.halt_reason.clone();
            }

            // 3) 报单被本地风控拒绝（下单成功后 `last_reject` 清空，游标不清）。
            if let Some(reject) = &live.last_reject {
                if Some(reject) != cursor.last_reject.as_ref() {
                    entries.push(ComplianceEntry {
                        ts: now,
                        kind: ComplianceKind::RiskReject,
                        account: account.clone(),
                        mode: mode.clone(),
                        instrument: None,
                        code: None,
                        source: Some("local_risk".into()),
                        message: reject.clone(),
                    });
                    cursor.last_reject = Some(reject.clone());
                }
            }

            // 4) 柜台连接事件（断开/重连/就绪）。
            if let Some(td) = remote {
                let start = cursor.conn_events.advance(&td.health.events, |e| e.ts);
                for event in &td.health.events[start..] {
                    entries.push(ComplianceEntry {
                        ts: event.ts,
                        kind: ComplianceKind::ConnEvent,
                        account: account.clone(),
                        mode: mode.clone(),
                        instrument: None,
                        code: snake(&event.state),
                        source: Some("ctp".into()),
                        message: match &event.detail {
                            Some(detail) => format!("{}（{detail}）", event.state.label()),
                            None => format!("柜台状态：{}", event.state.label()),
                        },
                    });
                }
            }

            // 5) 柜台/交易所拒单：把 `Order.message` 里的 `error_id` 结构化，
            //    这样「错误码 / 错误原文 / 来源 / 发生时间」四项都能独立检索。
            for order in &live.orders {
                if order.status != OrderStatus::Rejected {
                    continue;
                }
                if !cursor.rejected_orders.insert(order.id) {
                    continue;
                }
                let raw = order.message.as_deref().unwrap_or("未带错误说明");
                let (code, detail) = crate::compliance::split_ctp_error(raw);
                entries.push(ComplianceEntry {
                    ts: order.updated_at,
                    kind: ComplianceKind::OrderRejected,
                    account: account.clone(),
                    mode: mode.clone(),
                    instrument: Some(order.request.instrument.to_string()),
                    code,
                    source: Some("ctp".into()),
                    message: format!("委托 #{} 被柜台拒绝：{detail}", order.id),
                });
            }

            // 6) 报撤单笔数统计快照：计数有变化且距上次留痕 ≥ 60 秒时记一条。
            //    与快照轮询同源，既满足「监测记录可追溯」，又不会刷爆日志。
            let stats = &live.risk_stats;
            let mark = (stats.orders_today, stats.cancels_today);
            let due = cursor
                .stats_ts
                .map_or(true, |ts| (now - ts).num_seconds() >= 60);
            if mark != (0, 0) && due && cursor.stats_mark != Some(mark) {
                entries.push(ComplianceEntry {
                    ts: now,
                    kind: ComplianceKind::StatsSnapshot,
                    account: account.clone(),
                    mode: mode.clone(),
                    instrument: None,
                    code: None,
                    source: Some("local_risk".into()),
                    message: format!(
                        "笔数统计：报单 {} 笔 / 撤单 {} 笔 / 合计 {} 笔（上限 {} 笔）；被拒 报单 {} 撤单 {}；重复 报单 {} 撤单 {}；涉及合约 {} 个",
                        stats.orders_today,
                        stats.cancels_today,
                        stats.requests_today,
                        stats.max_requests_per_day,
                        stats.rejected_today,
                        stats.cancel_rejected_today,
                        stats.dup_orders_today,
                        stats.dup_cancels_today,
                        stats.by_instrument.len(),
                    ),
                });
                cursor.stats_mark = Some(mark);
                cursor.stats_ts = Some(now);
            }
        }

        self.write_compliance(entries);
    }

    /// 合规日志写入：失败只告警，不能反作用到交易主流程。
    fn write_compliance(&self, entries: Vec<ComplianceEntry>) {
        let Some(journal) = &self.compliance else {
            return;
        };
        if entries.is_empty() {
            return;
        }
        let mut j = journal.lock().unwrap_or_else(|e| e.into_inner());
        for entry in &entries {
            if let Err(e) = j.record(entry) {
                tracing::warn!(error = %e, "合规日志落盘失败");
                break;
            }
        }
    }

    /// 委托状态迁移落盘；失败只告警，不影响快照返回。
    fn persist_orders(&self, live: &LiveSnapshot) {
        let Some(journal) = &self.order_journal else {
            return;
        };
        let now = chrono::Local::now().naive_local();
        let mut j = journal.lock().unwrap_or_else(|e| e.into_inner());
        if let Err(e) = j.record_changes(&live.orders, now) {
            tracing::warn!(error = %e, "委托流水落盘失败");
        }
    }

    /// 设置/清除某「合约 + 方向」的独立止损止盈。
    pub fn set_position_stop(
        &self,
        instrument: InstrumentId,
        side: Side,
        levels: Option<StopLevels>,
    ) -> AppResult<()> {
        self.lock().set_position_stop(instrument, side, levels);
        Ok(())
    }

    /// 持仓或交易日变化时落盘；失败只告警，不阻塞交易主流程。
    fn persist_positions(&self, live: &LiveSnapshot) {
        let Some(store) = &self.position_store else {
            return;
        };
        let key = (live.trading_day, live.positions.clone());
        {
            let mut last = self.last_saved.lock().unwrap_or_else(|e| e.into_inner());
            if last.as_ref() == Some(&key) {
                return;
            }
            *last = Some(key);
        }
        let snap = StoredPositionSnapshot {
            ts: chrono::Local::now().naive_local(),
            account_name: self.account_name.clone().unwrap_or_else(|| "模拟盘".into()),
            mode: self.mode.as_str().to_string(),
            trading_day: live.trading_day,
            account: live.account.clone(),
            positions: live.positions.clone(),
        };
        if let Err(e) = store.save(&snap) {
            tracing::warn!(error = %e, "持仓快照落盘失败");
        }
    }

    pub fn gateway_snapshot(&self) -> Option<TdSnapshot> {
        let mut snap = self.gateway.as_ref()?.snapshot();
        // 柜台权益不含期权买方市值，展示前按本地最新价补齐（只改快照，不写账本）。
        self.lock()
            .adjust_gateway_account(&mut snap.account, &snap.positions);
        Some(snap)
    }

    /// 本地账本与柜台账本对账：只读比对，不改单、不补单。
    pub fn reconcile(&self) -> AppResult<ReconcileReport> {
        let Some(gw) = &self.gateway else {
            return Err(AppError::Config("模拟盘没有柜台账本可对账".into()));
        };
        let remote = gw.snapshot();
        let local = self.snapshot();
        Ok(reconcile(&local, &remote))
    }
}

/// 拉取 CTP 合约表：启动交易网关，等 `ReqQryInstrument` 回报收齐后立即停止。
///
/// 启动时用它刷新 `config/instruments.toml`；超时返回错误，调用方按
/// 「本次未刷新」处理即可，不应中断程序启动。
pub fn fetch_ctp_instruments(
    config: CtpTdConfig,
    specs: Arc<dyn yixin_core::SpecSource>,
    timeout: std::time::Duration,
) -> AppResult<Vec<TdInstrument>> {
    let (gateway, _events) = TdGateway::new(config, specs, TradingCalendar::default());
    gateway
        .start()
        .map_err(|e| AppError::External(format!("网关启动失败: {e}")))?;
    let deadline = std::time::Instant::now() + timeout;
    while std::time::Instant::now() < deadline {
        // 驱动网关心跳：结算确认与查询都在心跳线程里发出，
        // 不跑心跳柜台不会应答任何请求（合约表必然超时）。
        let _ = gateway.snapshot();
        if gateway.instruments_ready() {
            let list = gateway.instruments();
            gateway.stop();
            return Ok(list);
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    gateway.stop();
    Err(AppError::Config(format!(
        "等待 CTP 合约表超时（{} 秒）",
        timeout.as_secs()
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use yixin_core::ParamValue;
    use yixin_core::{
        Direction, InstrumentId, Money, Offset, Order, OrderRequest, OrderStatus, Price,
    };

    fn trade(id: &str, day: u32) -> Trade {
        Trade {
            id: id.to_string(),
            order_id: 0,
            instrument: InstrumentId::new("SHFE", "rb2601"),
            trading_day: chrono::NaiveDate::from_ymd_opt(2026, 1, day.clamp(1, 28))
                .expect("2026-01-01..28 有效"),
            direction: Direction::Buy,
            offset: Offset::Open,
            price: Price::from_f64(3500.0, 1.0),
            qty: 1,
            ts: chrono::NaiveDate::from_ymd_opt(2026, 1, day.clamp(1, 28))
                .and_then(|d| d.and_hms_opt(9, 0, 0))
                .expect("2026-01-01..28 09:00 有效"),
            commission: Money::ZERO,
            realized_pnl: Money::ZERO,
            combo: None,
            account: String::new(),
            order_ref: String::new(),
        }
    }

    fn live_snapshot() -> LiveSnapshot {
        let equity = Money::from_yuan(100_000.0);
        let mut live = LiveSnapshot {
            strategy_instances: Vec::new(),
            account: yixin_core::Account::new(equity),
            positions: Vec::new(),
            orders: Vec::new(),
            last_prices: Default::default(),
            halted: false,
            halt_reason: None,
            trading_day: None,
            trade_count: 0,
            day_pnl: Money::ZERO,
            day_start_equity: equity,
            trades: Vec::new(),
            last_reject: None,
            alerts: Vec::new(),
            risk_stats: Default::default(),
            equity_curve: Vec::new(),
            position_stops: Vec::new(),
            algos: Vec::new(),
            portfolio_greeks: Vec::new(),
            bar_period: "1m".into(),
            costs: yixin_scope_engine::CostBreakdown {
                commission: Money::ZERO,
                slippage: Money::ZERO,
                realized: Money::ZERO,
                net: Money::ZERO,
                by_product: Vec::new(),
            },
        };
        // 本地增量合成流水（假 TradeID）。
        live.trades = vec![trade("T1", 1)];
        live.trade_count = 1;
        live
    }

    #[test]
    fn fills_inherit_combo_from_orders() {
        let mut live = live_snapshot();
        let mut t = trade("T1", 1);
        t.order_id = 7;
        live.trades = vec![t];
        let stamp = chrono::NaiveDate::from_ymd_opt(2026, 1, 1)
            .unwrap()
            .and_hms_opt(9, 0, 0)
            .unwrap();
        live.orders = vec![Order {
            id: 7,
            request: OrderRequest::market(
                InstrumentId::new("SHFE", "rb2601"),
                Direction::Buy,
                Offset::Open,
                1,
            )
            .with_combo(Some("combo-1".into())),
            order_ref: "000001".into(),
            order_sys_id: None,
            status: OrderStatus::Filled,
            filled_qty: 1,
            avg_fill_price: Some(Price::from_f64(3500.0, 1.0)),
            created_at: stamp,
            updated_at: stamp,
            message: None,
        }];
        backfill_trade_combo(&mut live);
        assert_eq!(live.trades[0].combo.as_deref(), Some("combo-1"));
        // 已带标签的成交不被覆盖（成交源头直接携带时以它为准）。
        live.trades[0].combo = Some("keep".into());
        backfill_trade_combo(&mut live);
        assert_eq!(live.trades[0].combo.as_deref(), Some("keep"));
    }

    #[test]
    fn gateway_fills_override_local_view() {
        let mut live = live_snapshot();
        unify_trades(
            &mut live,
            vec![trade("20261117000001", 2), trade("20261117000002", 3)],
        );
        assert_eq!(live.trade_count, 2);
        assert_eq!(live.trades[0].id, "20261117000001");
        assert_eq!(live.trades.len(), 2);
    }

    #[test]
    fn empty_gateway_fills_keep_local_view() {
        let mut live = live_snapshot();
        unify_trades(&mut live, Vec::new());
        assert_eq!(live.trade_count, 1);
        assert_eq!(live.trades.len(), 1);
        assert_eq!(live.trades[0].id, "T1");
    }

    /// 空转策略：实例管理测试用，不产生任何信号。
    struct Idle;

    impl yixin_strategy::Strategy for Idle {
        fn name(&self) -> &str {
            "idle"
        }
        fn on_init(
            &mut self,
            _ctx: &mut yixin_strategy::StrategyCtx,
        ) -> yixin_strategy::Result<()> {
            Ok(())
        }
        fn on_bar(
            &mut self,
            _ctx: &mut yixin_strategy::StrategyCtx,
            _b: &yixin_core::Bar,
        ) -> yixin_strategy::Result<()> {
            Ok(())
        }
    }

    fn instance_spec(name: &str, instrument: &str) -> StrategyInstanceSpec {
        StrategyInstanceSpec {
            name: name.into(),
            strategy: yixin_scope_app::dto::StrategyRef::Breakout {
                entry: 20,
                exit: 10,
                lots: 1,
            },
            instruments: vec![instrument.into()],
            params: std::collections::HashMap::new(),
            enabled: true,
            group: None,
        }
    }

    /// 合规日志：本地风控拒单落盘为 `risk_reject`，同一事件不重复写。
    #[test]
    fn compliance_logs_risk_reject_once() {
        let dir = tempfile::tempdir().unwrap();
        let specs: Arc<yixin_data::InstrumentSpecs> =
            Arc::new(yixin_data::InstrumentSpecs::new());
        let service = TradingService::paper(LiveConfig::default(), specs)
            .unwrap()
            .with_compliance(dir.path().join("compliance"));

        // 没有合约规格：下单被本地校验拒绝，`last_reject` 非空。
        // 用内置规格表里不存在的品种，避免依赖「空规格表」这一已变化的假设。
        let req = OrderRequest::market(
            InstrumentId::new("SHFE", "zzz9999"),
            Direction::Buy,
            Offset::Open,
            1,
        );
        assert!(service.place(req).unwrap().is_none(), "缺规格应被本地拒绝");
        // 连续两次快照：游标应保证只写一条。
        let _ = service.snapshot();
        let _ = service.snapshot();

        let mut all = String::new();
        for entry in std::fs::read_dir(dir.path().join("compliance")).unwrap() {
            all.push_str(&std::fs::read_to_string(entry.unwrap().path()).unwrap());
        }
        assert_eq!(all.lines().count(), 1, "同一拒单只写一条：{all}");
        assert!(all.contains("\"kind\":\"risk_reject\""), "{all}");
        assert!(all.contains("\"mode\":\"paper\""), "{all}");
    }

    /// 批量撤单：结果汇总写入合规日志（选测项「批量撤单」的取证入口）。
    #[test]
    fn compliance_logs_batch_cancel() {
        let dir = tempfile::tempdir().unwrap();
        let specs: Arc<yixin_data::InstrumentSpecs> =
            Arc::new(yixin_data::InstrumentSpecs::new());
        let service = TradingService::paper(LiveConfig::default(), specs)
            .unwrap()
            .with_compliance(dir.path().join("compliance"));

        // 没有活动委托：未命中 1 笔，不会报错，但必须留下汇总记录。
        let report = service
            .cancel_batch(CancelScope::Selected(vec![9_999]))
            .unwrap();
        assert_eq!(report.skipped, 1);
        assert_eq!(report.submitted, 0);

        let mut all = String::new();
        for entry in std::fs::read_dir(dir.path().join("compliance")).unwrap() {
            all.push_str(&std::fs::read_to_string(entry.unwrap().path()).unwrap());
        }
        assert!(all.contains("\"kind\":\"batch_cancel\""), "{all}");
        assert!(all.contains("未命中 1 笔"), "{all}");
    }

    #[test]
    fn instance_management_roundtrip() {
        let specs: Arc<yixin_data::InstrumentSpecs> =
            Arc::new(yixin_data::InstrumentSpecs::new());
        let service = TradingService::paper(LiveConfig::default(), specs.clone())
            .unwrap()
            .with_subscribed(vec![InstrumentId::new("SHFE", "rb2601")]);

        // 订阅校验：未订阅合约必须被拒绝。
        let bad = instance_spec("越权实例", "CZCE.xx701");
        assert!(
            service
                .add_instance(bad, specs.clone(), Box::new(Idle))
                .is_err()
        );

        // 正常添加：会话不预置策略，首个实例号从 1 开始；视图含配置与统计初值。
        let view = service
            .add_instance(
                instance_spec("唐奇安实例", "SHFE.rb2601"),
                specs.clone(),
                Box::new(Idle),
            )
            .unwrap();
        assert_eq!(view.id, 1);
        assert!(view.enabled);
        assert_eq!(view.trade_count, 0);
        assert_eq!(service.instance_views().len(), 1);
        assert_eq!(service.instance_specs().len(), 1);

        // 启停镜像同步到配置；按实例号可查回配置。
        service.set_instance_enabled(view.id, false).unwrap();
        assert!(!service.instance_spec(view.id).unwrap().enabled);
        assert!(
            !service
                .instance_views()
                .into_iter()
                .find(|v| v.id == view.id)
                .unwrap()
                .enabled
        );

        // 参数编辑：热加载后参数快照刷新，镜像配置同步为新参数且回到启用。
        let mut spec = service.instance_spec(view.id).unwrap();
        spec.params.insert("entry".into(), ParamValue::Number(30.0));
        let reloaded = service
            .reload_instance(view.id, Box::new(Idle), "breakout")
            .unwrap();
        assert!(reloaded.enabled, "热加载会把实例重新启用");
        service.update_instance_spec(view.id, spec).unwrap();
        let saved = service.instance_spec(view.id).unwrap();
        assert_eq!(saved.params.get("entry"), Some(&ParamValue::Number(30.0)));
        assert!(saved.enabled, "镜像配置跟着热加载同步为启用");

        // 移除：引擎与镜像同步清空。
        service.remove_instance(view.id).unwrap();
        assert!(service.instance_views().iter().all(|v| v.id != view.id));
        assert!(service.instance_specs().is_empty());
        assert!(service.instance_spec(view.id).is_none());
        assert!(service.remove_instance(view.id).is_err(), "重复移除应报错");
    }
}
