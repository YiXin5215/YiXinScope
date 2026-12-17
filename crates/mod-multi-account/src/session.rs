//! 账户会话：一个账户一个槽位、一个停止标志、一个事件泵。
//!
//! 会话内部直接复用 [`TradingService`]（撮合/账本/流水/合规/对账零改动），
//! 本层只负责：生命周期状态机、行情 tick 驱动与 K 线合成、断流熔断、
//! 停止等待与槽位清理。停止标志按会话隔离——停一个账户不会影响其他账户。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, RecvTimeoutError};
use yixin_scope_app::error::AppResult;
use yixin_core::{AccountId, Bar, InstrumentId, Tick, Timeframe, TradingCalendar};
use yixin_data::{BarStore, InstrumentSpecs};
use yixin_scope_engine::LiveSnapshot;
use yixin_scope_mod_strategy_trading::{
    SessionEvents, SessionSlot, TradingMode, TradingService, spawn_replay, stop_and_wait,
};

use crate::dto::{AccountSessionState, SessionSummary, TradingPoll, TradingSnapshot};
use crate::sink::SinkCell;

/// 停止会话时等待后台线程退出的默认上限：CTP 登出与网关释放都算在内。
pub const STOP_WAIT: Duration = Duration::from_secs(8);

/// 行情断流处置方式（由 `[multi_account].stale_action` 映射）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StalePolicy {
    /// 只告警，不限制下单。
    Alert,
    /// 禁止开仓（平仓不受限）。
    BlockOpen,
    /// 熔断：禁止开仓并撤销全部挂单。
    Halt,
}

/// CTP 会话的行情驱动参数。
pub struct CtpSessionOptions {
    /// 会话主合约：断流判定的交易时段依据。
    pub instrument: InstrumentId,
    /// 驱动周期；`None` 为逐笔驱动。
    pub drive_period: Option<Timeframe>,
    /// 需要合成的周期（1m 恒在，驱动周期不是 1m 时追加）。
    pub synth_periods: Vec<Timeframe>,
    /// 旧版单实例合成口径（回滚开关）。
    pub legacy_synthesis: bool,
    /// 行情落盘开关：共享行情组内只有被选为录制者的账户为真。
    pub record_market_data: Arc<AtomicBool>,
    /// 断流阈值（秒）；0 关闭断流判定。
    pub stale_quote_secs: u64,
    pub stale_policy: StalePolicy,
    pub specs: Arc<InstrumentSpecs>,
    pub calendar: TradingCalendar,
    /// K 线落盘目标；`None` 时只合成不落盘。
    pub bar_store: Option<BarStore>,
    /// 会话退出时的清理回调（壳层用它把账户从共享行情枢纽上摘除）。
    pub on_stopped: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl CtpSessionOptions {
    fn session_in(&self, now: chrono::NaiveTime) -> bool {
        self.specs
            .get(&self.instrument)
            .map(|s| s.is_in_session(now))
            .unwrap_or(false)
    }
}

/// 一个账户的交易会话。
pub struct AccountSession {
    account: Option<AccountId>,
    account_name: Option<String>,
    mode: TradingMode,
    slot: SessionSlot,
    stop: Arc<AtomicBool>,
    sink: Arc<SinkCell>,
    state: Mutex<AccountSessionState>,
    /// 会话订阅的合约（摘要展示与测试断言）。
    subscribed: Vec<InstrumentId>,
    started_at: chrono::DateTime<chrono::Local>,
}

impl AccountSession {
    /// 绑定一个已装好 [`TradingService`] 的槽位，登记账户与停止标志。
    ///
    /// 只构造对象，不启动线程：调用方先注册、后 [`Self::start_ctp`] /
    /// [`Self::start_paper`]，注册失败时直接丢弃即可（槽位随 Arc 释放）。
    pub fn attach(
        account: Option<AccountId>,
        slot: SessionSlot,
        stop: Arc<AtomicBool>,
        sink: Arc<SinkCell>,
        subscribed: Vec<InstrumentId>,
    ) -> AppResult<Arc<Self>> {
        let (mode, account_name) = {
            let guard = slot.lock().unwrap_or_else(|e| e.into_inner());
            let service = guard
                .as_ref()
                .ok_or_else(|| yixin_scope_app::error::AppError::Config("会话槽位为空".into()))?;
            (service.mode(), service.account_name().map(str::to_string))
        };
        Ok(Arc::new(AccountSession {
            account,
            account_name,
            mode,
            slot,
            stop,
            sink,
            state: Mutex::new(AccountSessionState::Connecting),
            subscribed,
            started_at: chrono::Local::now(),
        }))
    }

    pub fn account(&self) -> Option<&AccountId> {
        self.account.as_ref()
    }

    pub fn account_name(&self) -> Option<&str> {
        self.account_name.as_deref()
    }

    pub fn mode(&self) -> TradingMode {
        self.mode
    }

    pub fn slot(&self) -> &SessionSlot {
        &self.slot
    }

    pub fn stop_flag(&self) -> &Arc<AtomicBool> {
        &self.stop
    }

    pub fn started_at(&self) -> chrono::DateTime<chrono::Local> {
        self.started_at
    }

    /// 会话槽位是否仍持有交易服务（回放/交易线程未退出）。
    pub fn is_running(&self) -> bool {
        let guard = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        guard.is_some()
    }

    pub fn state(&self) -> AccountSessionState {
        *self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn set_state(&self, state: AccountSessionState) {
        let changed = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if *guard == state {
                false
            } else {
                *guard = state;
                true
            }
        };
        if changed {
            self.sink.state(self.account.as_ref(), state);
        }
    }

    /// 在会话槽位上执行只读/下单操作。
    pub fn service<T>(
        &self,
        f: impl FnOnce(&TradingService) -> Result<T, String>,
    ) -> Result<T, String> {
        let guard = self
            .slot
            .lock()
            .map_err(|_| "交易服务状态损坏（锁中毒）".to_string())?;
        let service = guard
            .as_ref()
            .ok_or_else(|| "当前没有运行中的交易会话".to_string())?;
        f(service)
    }

    /// 启动模拟盘回放：逐 bar 或逐 tick 驱动，线程退出时清空槽位。
    pub fn start_paper(
        self: &Arc<Self>,
        bars: Vec<Bar>,
        ticks: Vec<Tick>,
        interval_ms: u64,
    ) -> AppResult<()> {
        if bars.is_empty() && ticks.is_empty() {
            return Err(yixin_scope_app::error::AppError::Config(
                "回放计划为空：没有可驱动的行情".into(),
            ));
        }
        self.set_state(AccountSessionState::Ready);
        let on_snapshot = {
            let this = Arc::clone(self);
            move |snap: &LiveSnapshot| this.sink.snapshot(this.account.as_ref(), snap)
        };
        let on_error = {
            let this = Arc::clone(self);
            move |msg: &str| this.sink.error(this.account.as_ref(), msg)
        };
        let on_stopped = {
            let this = Arc::clone(self);
            move || {
                this.set_state(AccountSessionState::Stopped);
                this.sink.stopped(this.account.as_ref());
            }
        };
        spawn_replay(
            self.slot.clone(),
            self.stop.clone(),
            bars,
            ticks,
            interval_ms,
            SessionEvents {
                on_snapshot: Box::new(on_snapshot),
                on_error: Box::new(on_error),
                on_stopped: Box::new(on_stopped),
            },
        );
        Ok(())
    }

    /// 启动 CTP 会话：先起事件泵，再启动交易网关；网关启动失败会回收槽位。
    pub fn start_ctp(
        self: &Arc<Self>,
        events: Receiver<yixin_core::Event>,
        ticks: Receiver<Tick>,
        opts: CtpSessionOptions,
    ) -> AppResult<()> {
        self.set_state(AccountSessionState::Connecting);
        let this = Arc::clone(self);
        std::thread::spawn(move || this.run_ctp(events, ticks, opts));
        // 网关启动在泵线程开始消费之后：回报先落在通道里，不会丢。
        match self.service(|service| service.start_gateway().map_err(|e| e.to_string())) {
            Ok(()) => Ok(()),
            Err(e) => {
                // 启动失败：置停止标志让泵线程退出并清空槽位，避免界面停在「运行中」。
                self.stop.store(true, Ordering::SeqCst);
                let _ = stop_and_wait(&self.slot, &self.stop, Duration::from_secs(3));
                self.set_state(AccountSessionState::Failed);
                self.sink.error(self.account.as_ref(), &e);
                Err(yixin_scope_app::error::AppError::Config(e))
            }
        }
    }

    /// CTP 事件泵：tick 驱动、柜台事件处理、每秒定时同步、断流熔断与收尾。
    fn run_ctp(
        self: Arc<Self>,
        events: Receiver<yixin_core::Event>,
        ticks: Receiver<Tick>,
        opts: CtpSessionOptions,
    ) {
        // tick 会话不驱动 bar 且不落盘时，事后没有任何 bar 可回放，必须显式告知。
        if opts.drive_period.is_none() && !opts.record_market_data.load(Ordering::Relaxed) {
            self.sink.error(
                self.account.as_ref(),
                &format!(
                    "{} 为 tick 会话且已关闭行情落盘：本区间不会有 bar 数据，事后无法按 bar 回放",
                    opts.instrument
                ),
            );
        }
        let mut synth = LiveSynthesis::new(opts.synth_periods.clone(), opts.legacy_synthesis);
        let mut last_timer = Instant::now();
        // 快照限频：状态变化几乎每 tick 都发生，前端面板 4~5Hz 足够流畅。
        const SNAPSHOT_MIN_INTERVAL: Duration = Duration::from_millis(200);
        let mut last_snapshot: Option<Instant> = None;
        let mut last_tick_at = Instant::now();
        let mut md_stale = false;
        let mut first_tick = true;

        loop {
            if self.stop.load(Ordering::SeqCst) {
                break;
            }
            let tick = ticks.recv_timeout(Duration::from_millis(100));
            let mut snapshot = None;
            // 锁内只记录待落盘的 K 线，写文件放到锁外，避免持锁做整文件重写。
            let mut pending_bars: Vec<Bar> = Vec::new();
            {
                // 锁中毒不退出线程：策略 panic 已由 TradingService 捕获转成错误。
                let guard = self.slot.lock().unwrap_or_else(|e| e.into_inner());
                let Some(service) = guard.as_ref() else {
                    break;
                };
                let mut changed = false;
                match tick {
                    Ok(t) => {
                        last_tick_at = Instant::now();
                        if first_tick {
                            first_tick = false;
                            self.set_state(AccountSessionState::Ready);
                        }
                        if md_stale {
                            md_stale = false;
                            service.set_market_data_halt(None);
                            self.set_state(AccountSessionState::Ready);
                            tracing::info!(account = ?self.account, "行情恢复，解除断流熔断");
                        }
                        for (period, bar) in synth.on_tick(&t) {
                            if period == Timeframe::M1
                                && opts.record_market_data.load(Ordering::Relaxed)
                            {
                                pending_bars.push(bar.clone());
                            }
                            if opts.drive_period == Some(period)
                                && let Err(e) = service.feed_bar(bar)
                            {
                                self.sink.error(self.account.as_ref(), &e.to_string());
                            }
                        }
                        if let Err(e) = service.feed_tick(t) {
                            self.sink.error(self.account.as_ref(), &e.to_string());
                        }
                        changed = true;
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => {
                        if !self.stop.load(Ordering::SeqCst) {
                            self.sink.error(
                                self.account.as_ref(),
                                &format!("{} 行情通道已断开，交易线程退出", opts.instrument),
                            );
                        }
                        break;
                    }
                }
                while let Ok(event) = events.try_recv() {
                    if let Err(e) = service.on_event(event) {
                        self.sink.error(self.account.as_ref(), &e.to_string());
                    }
                    changed = true;
                }
                if last_timer.elapsed() >= Duration::from_secs(1) {
                    // 没有 tick 时也要推进交易日/盯市，并同步柜台资金与持仓。
                    let _ = service.on_event(yixin_core::Event::Timer(
                        chrono::Local::now().naive_local(),
                    ));
                    let _ = service.sync_gateway();
                    last_timer = Instant::now();
                    changed = true;
                }
                // 断流判定：只在交易时段判定，避开收盘后的正常静默。
                if opts.stale_quote_secs > 0 {
                    let in_session = opts.session_in(chrono::Local::now().time());
                    let silent =
                        last_tick_at.elapsed() >= Duration::from_secs(opts.stale_quote_secs);
                    if in_session && silent && !md_stale {
                        md_stale = true;
                        let reason = format!("行情 {} 秒无更新，已暂停开仓", opts.stale_quote_secs);
                        service.set_market_data_halt(Some(reason.clone()));
                        if opts.stale_policy == StalePolicy::Halt {
                            let _ = service.emergency_stop(Some(reason.clone()));
                        }
                        if opts.stale_policy != StalePolicy::Alert {
                            self.set_state(AccountSessionState::Degraded);
                        }
                        tracing::warn!(account = ?self.account, %reason, "行情断流熔断");
                        self.sink.error(self.account.as_ref(), &reason);
                        changed = true;
                    }
                }
                let snapshot_due =
                    last_snapshot.is_none_or(|at| at.elapsed() >= SNAPSHOT_MIN_INTERVAL);
                if changed && snapshot_due {
                    last_snapshot = Some(Instant::now());
                    snapshot = Some(service.snapshot());
                }
            }
            if let Some(store) = opts.bar_store.as_ref() {
                for bar in pending_bars.drain(..) {
                    append_live_bar(store, &bar);
                }
            }
            if let Some(s) = snapshot {
                self.sink.snapshot(self.account.as_ref(), &s);
            }
        }

        // 停止前补一次快照：限频可能吞掉最后几笔流水。
        let mut final_snapshot: Option<LiveSnapshot> = None;
        let mut guard = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(service) = guard.as_ref() {
            let _ = service.sync_gateway();
            let _ = service.on_event(yixin_core::Event::Stop);
            service.stop_gateway();
            final_snapshot = Some(service.snapshot());
        }
        *guard = None;
        if let Some(snapshot) = final_snapshot {
            self.sink.snapshot(self.account.as_ref(), &snapshot);
        }
        // 停止时补齐所有未完成的 K 线（只有 1m 参与落盘）。
        if opts.record_market_data.load(Ordering::Relaxed)
            && let Some(store) = opts.bar_store.as_ref()
        {
            for (period, bar) in synth.drain() {
                if period == Timeframe::M1 {
                    append_live_bar(store, &bar);
                }
            }
        }
        if let Some(cb) = opts.on_stopped.as_ref() {
            cb();
        }
        self.set_state(AccountSessionState::Stopped);
        self.sink.stopped(self.account.as_ref());
    }

    /// 请求停止并等待会话线程退出。返回 `false` 表示超时后仍在收尾。
    pub fn stop(&self, timeout: Duration) -> bool {
        let stopped = stop_and_wait(&self.slot, &self.stop, timeout);
        if stopped {
            self.set_state(AccountSessionState::Stopped);
        }
        stopped
    }

    /// 立刻回收槽位（启动失败/装配失败时使用）：不等待后台线程。
    pub fn abort(&self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Ok(mut guard) = self.slot.lock() {
            *guard = None;
        }
        self.set_state(AccountSessionState::Stopped);
    }

    pub fn snapshot(&self) -> TradingSnapshot {
        let guard = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        match guard.as_ref() {
            Some(service) => TradingSnapshot {
                running: true,
                mode: service.mode().as_str().into(),
                account_name: service.account_name().map(str::to_string),
                account_id: self.account.clone(),
                state: self.state(),
                live: Some(service.snapshot()),
                gateway: service.gateway_snapshot(),
            },
            None => TradingSnapshot {
                running: false,
                mode: self.mode.as_str().into(),
                account_name: self.account_name.clone(),
                account_id: self.account.clone(),
                state: self.state(),
                live: None,
                gateway: None,
            },
        }
    }

    pub fn poll(&self) -> TradingPoll {
        let guard = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        match guard.as_ref() {
            Some(service) => TradingPoll {
                running: true,
                mode: service.mode().as_str().into(),
                account_name: service.account_name().map(str::to_string),
                account_id: self.account.clone(),
                state: self.state(),
                gateway: service.gateway_snapshot(),
            },
            None => TradingPoll {
                running: false,
                mode: self.mode.as_str().into(),
                account_name: self.account_name.clone(),
                account_id: self.account.clone(),
                state: self.state(),
                gateway: None,
            },
        }
    }

    pub fn summary(&self) -> SessionSummary {
        SessionSummary {
            account_id: self.account.clone(),
            account_name: self.account_name.clone(),
            mode: self.mode.as_str().into(),
            state: self.state(),
            running: self.is_running(),
            started_at: self.started_at.to_rfc3339(),
            subscribed: self.subscribed.len(),
        }
    }
}

/// 把已合成的 1 分钟 K 线写入数据目录；并发保护在 [`BarStore`] 内部。
fn append_live_bar(store: &BarStore, bar: &Bar) {
    if let Err(e) = store.append(&bar.instrument, "1m", std::slice::from_ref(bar)) {
        // 落盘失败不能只落一条 warn：会话继续跑但数据静默断档，必须计数上报。
        if let Some(counters) = yixin_core::global_counters() {
            counters.inc_live_bar_write_failures();
        }
        tracing::warn!(error = %e, instrument = %bar.instrument, "tick 合成 K 线落盘失败");
    }
}

/// 实盘 K 线合成：默认按 `(合约, 周期)` 隔离，`legacy` 开关回退到旧单实例路径。
///
/// 旧路径所有合约的 tick 共用一个 1m 合成器，多标的会话会把不同合约的成交
/// 写进同一根 K 线；保留它只为线上出问题时能一键回退，不作为正常路径。
enum LiveSynthesis {
    PerInstrument(yixin_data::BarSet),
    Legacy(Option<yixin_data::BarBuilder>),
}

impl LiveSynthesis {
    fn new(periods: Vec<Timeframe>, legacy: bool) -> Self {
        if legacy {
            LiveSynthesis::Legacy(None)
        } else {
            LiveSynthesis::PerInstrument(yixin_data::BarSet::new(periods))
        }
    }

    fn on_tick(&mut self, tick: &Tick) -> Vec<(Timeframe, Bar)> {
        match self {
            LiveSynthesis::PerInstrument(set) => set.on_tick(tick),
            LiveSynthesis::Legacy(builder) => builder
                .get_or_insert_with(yixin_data::BarBuilder::new)
                .on_tick(tick)
                .map(|b| vec![(Timeframe::M1, b)])
                .unwrap_or_default(),
        }
    }

    /// 补齐所有未闭合的 K 线（停止时调用）。
    fn drain(&mut self) -> Vec<(Timeframe, Bar)> {
        match self {
            LiveSynthesis::PerInstrument(set) => set.drain_current(),
            LiveSynthesis::Legacy(builder) => builder
                .as_mut()
                .and_then(|b| b.take_current())
                .map(|b| vec![(Timeframe::M1, b)])
                .unwrap_or_default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::MultiAccountService;
    use crate::sink::SessionSink;
    use std::sync::Mutex;
    use yixin_core::Price;
    use yixin_scope_engine::LiveConfig;

    fn specs() -> Arc<InstrumentSpecs> {
        Arc::new(InstrumentSpecs::new())
    }

    fn instrument() -> InstrumentId {
        "SHFE.rb2601".parse().unwrap()
    }

    /// 连续 n 笔递增价格的 tick：模拟盘撮合需要可成交的盘口。
    fn ticks(n: usize) -> Vec<Tick> {
        let day = chrono::NaiveDate::from_ymd_opt(2026, 12, 11).unwrap();
        (0..n)
            .map(|i| {
                let px = 3000 + i as i64 * 10;
                Tick {
                    instrument: instrument(),
                    trading_day: day,
                    dt: day.and_hms_opt(9, 1, 0).unwrap(),
                    last: Price(px),
                    open: Price(px),
                    high: Price(px),
                    low: Price(px),
                    pre_close: Price(px),
                    volume: (i as i64 + 1) * 10,
                    open_interest: 1000,
                    bid1: Some(Price(px - 1)),
                    ask1: Some(Price(px + 1)),
                    limit_up: None,
                    limit_down: None,
                    bids: Vec::new(),
                    asks: Vec::new(),
                }
            })
            .collect()
    }

    fn paper_session(name: &str, sink: &Arc<SinkCell>) -> Arc<AccountSession> {
        let service = TradingService::paper(LiveConfig::default(), specs()).unwrap();
        let slot: SessionSlot = Arc::new(Mutex::new(Some(service)));
        AccountSession::attach(
            Some(AccountId::new(name).unwrap()),
            slot,
            Arc::new(AtomicBool::new(false)),
            sink.clone(),
            vec![instrument()],
        )
        .unwrap()
    }

    /// 记录会话事件：断言「事件都带账户标识」与「停止事件只发一次」。
    #[derive(Default)]
    struct Recorder {
        states: Mutex<Vec<(Option<String>, AccountSessionState)>>,
        stopped: Mutex<Vec<Option<String>>>,
        snapshots: Mutex<usize>,
    }

    impl Recorder {
        fn snapshot_count(&self) -> usize {
            *self.snapshots.lock().unwrap()
        }
    }

    fn account_of(account: Option<&AccountId>) -> Option<String> {
        account.map(|a| a.as_str().to_string())
    }

    impl SessionSink for Recorder {
        fn snapshot(&self, _account: Option<&AccountId>, _snapshot: &LiveSnapshot) {
            *self.snapshots.lock().unwrap() += 1;
        }

        fn error(&self, _account: Option<&AccountId>, _message: &str) {}

        fn stopped(&self, account: Option<&AccountId>) {
            self.stopped.lock().unwrap().push(account_of(account));
        }

        fn state(&self, account: Option<&AccountId>, state: AccountSessionState) {
            self.states
                .lock()
                .unwrap()
                .push((account_of(account), state));
        }
    }

    fn wait_until(mut check: impl FnMut() -> bool, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            if check() {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn 多账户会话独立停止且事件按账户隔离() {
        let sink = SinkCell::new();
        let recorder = Arc::new(Recorder::default());
        sink.set(recorder.clone());
        let hub = MultiAccountService::new();
        let alpha = paper_session("alpha", &sink);
        let beta = paper_session("beta", &sink);
        hub.install(alpha.clone()).unwrap();
        hub.install(beta.clone()).unwrap();
        alpha.start_paper(Vec::new(), ticks(40), 20).unwrap();
        beta.start_paper(Vec::new(), ticks(40), 20).unwrap();
        assert!(
            wait_until(|| recorder.snapshot_count() > 0, Duration::from_secs(3)),
            "会话启动后应至少产生一次快照"
        );

        // 停 alpha：只回收 alpha 的槽位与注册，beta 必须继续运行。
        assert_eq!(
            hub.stop(Some("alpha"), Duration::from_secs(3)),
            Ok(true),
            "停止 alpha 应成功"
        );
        assert!(!alpha.is_running());
        assert_eq!(alpha.state(), AccountSessionState::Stopped);
        assert!(beta.is_running(), "停一个账户不得影响其他账户");
        assert_eq!(hub.list().len(), 1, "已停止的账户应从注册表移除");

        // 停止后的快照仍可读，且状态与账户标识明确（前端据此显示已停止）。
        let snap = alpha.snapshot();
        assert!(!snap.running);
        assert_eq!(snap.mode, "paper");
        assert_eq!(
            snap.account_id.as_ref().map(AccountId::as_str),
            Some("alpha")
        );
        assert_eq!(snap.state, AccountSessionState::Stopped);

        let report = hub.stop_all(Duration::from_secs(3));
        assert_eq!(report.stopped, 1, "alpha 已停止，stop_all 只应停 beta");
        assert!(report.failed.is_empty(), "beta 应在超时内正常收尾");
        assert!(!beta.is_running());

        let stopped = recorder.stopped.lock().unwrap();
        assert_eq!(
            stopped
                .iter()
                .filter(|a| a.as_deref() == Some("alpha"))
                .count(),
            1
        );
        assert_eq!(
            stopped
                .iter()
                .filter(|a| a.as_deref() == Some("beta"))
                .count(),
            1
        );
        let states = recorder.states.lock().unwrap();
        assert!(
            states.iter().all(|(acc, _)| acc.is_some()),
            "多账户会话的状态事件必须带账户标识"
        );
    }

    #[test]
    fn 未注册账户停止返回明确错误且不影响其他会话() {
        let sink = SinkCell::new();
        let hub = MultiAccountService::new();
        let alpha = paper_session("alpha", &sink);
        hub.install(alpha.clone()).unwrap();
        assert!(
            hub.stop(Some("nobody"), Duration::from_millis(50)).is_err(),
            "未注册账户应返回错误而不是静默成功"
        );
        assert!(hub.find(Some("alpha")).is_some());
    }
}
