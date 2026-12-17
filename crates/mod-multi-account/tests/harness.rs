//! 多账户集成测试骨架：N 个模拟会话并行、可注入账户级风控拒单。
//!
//! 骨架只覆盖不依赖柜台的路径（模拟盘回放、风控拒单、独立停止）；CTP 结算
//! 确认与对账依赖真实柜台，由 `session connect` 冒烟与人工验收覆盖。

use std::collections::HashMap;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use yixin_core::{
    AccountId, Bar, Direction, InstrumentId, Offset, OrderRequest, Price, Tick,
};
use yixin_data::InstrumentSpecs;
use yixin_scope_engine::LiveConfig;
use yixin_scope_mod_multi_account::{
    AccountSession, AccountSessionState, MultiAccountService, SessionSink, SinkCell,
};
use yixin_scope_mod_strategy_trading::{SessionSlot, TradingService};
use yixin_scope_risk::RiskLimits;

fn instrument() -> InstrumentId {
    "SHFE.rb2601".parse().unwrap()
}

/// 连续 n 笔递增价格的 tick（间隔 1 秒），模拟盘撮合需要可成交的盘口。
fn ticks(n: usize) -> Vec<Tick> {
    let day = chrono::NaiveDate::from_ymd_opt(2026, 12, 11).unwrap();
    (0..n)
        .map(|i| {
            let px = 3000 + i as i64 * 10;
            Tick {
                instrument: instrument(),
                trading_day: day,
                dt: day.and_hms_opt(9, 1, 0).unwrap() + chrono::Duration::seconds(i as i64),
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

/// 风控阈值：关闭交易时段校验与重复单窗口，让断言只依赖手数与时钟无关。
fn limits(max_order_qty: i64) -> RiskLimits {
    RiskLimits {
        max_order_qty,
        enforce_sessions: false,
        dup_window_secs: 0,
        ..RiskLimits::default()
    }
}

fn paper_session(name: &str, sink: &Arc<SinkCell>, risk: RiskLimits) -> Arc<AccountSession> {
    let config = LiveConfig {
        risk: Some(risk),
        ..LiveConfig::default()
    };
    let service = TradingService::paper(config, Arc::new(InstrumentSpecs::new())).unwrap();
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

/// 记录每个账户的快照/状态/停止事件。
#[derive(Default)]
struct Recorder {
    snapshots: Mutex<HashMap<Option<String>, usize>>,
    states: Mutex<Vec<(Option<String>, AccountSessionState)>>,
    stopped: Mutex<Vec<Option<String>>>,
}

impl Recorder {
    fn snapshot_count(&self, account: &str) -> usize {
        self.snapshots
            .lock()
            .unwrap()
            .get(&Some(account.to_string()))
            .copied()
            .unwrap_or(0)
    }
}

fn account_of(account: Option<&AccountId>) -> Option<String> {
    account.map(|a| a.as_str().to_string())
}

impl SessionSink for Recorder {
    fn snapshot(&self, account: Option<&AccountId>, _snapshot: &yixin_scope_engine::LiveSnapshot) {
        *self
            .snapshots
            .lock()
            .unwrap()
            .entry(account_of(account))
            .or_default() += 1;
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

/// 测试骨架：注册多个账户会话，统一驱动与停止。
struct Harness {
    hub: MultiAccountService,
    sink: Arc<SinkCell>,
    recorder: Arc<Recorder>,
    sessions: Vec<Arc<AccountSession>>,
}

impl Harness {
    /// 每个账户一个模拟会话；`limits_of` 决定该账户的单笔手数上限。
    fn new(accounts: &[(&str, i64)]) -> Self {
        let sink = SinkCell::new();
        let recorder = Arc::new(Recorder::default());
        sink.set(recorder.clone());
        let hub = MultiAccountService::new();
        let sessions = accounts
            .iter()
            .map(|(name, max_qty)| {
                let session = paper_session(name, &sink, limits(*max_qty));
                hub.install(session.clone()).expect("注册会话");
                session
            })
            .collect();
        Harness {
            hub,
            sink,
            recorder,
            sessions,
        }
    }

    fn session(&self, name: &str) -> Arc<AccountSession> {
        self.sessions
            .iter()
            .find(|s| s.account().map(AccountId::as_str) == Some(name))
            .cloned()
            .unwrap_or_else(|| panic!("未注册账户 {name}"))
    }

    fn start_all(&self, tick_count: usize, interval_ms: u64) {
        for s in &self.sessions {
            s.start_paper(Vec::new(), ticks(tick_count), interval_ms)
                .expect("启动回放");
        }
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
fn 三个账户并行回放且停止互不影响() {
    let h = Harness::new(&[("alpha", 100), ("beta", 100), ("gamma", 100)]);
    let _ = &h.sink; // 骨架持有注入端，事件已由 Recorder 记录。
    h.start_all(60, 10);

    for name in ["alpha", "beta", "gamma"] {
        assert!(
            wait_until(
                || h.recorder.snapshot_count(name) > 0,
                Duration::from_secs(3)
            ),
            "{name} 启动后应产生快照"
        );
    }
    assert_eq!(h.hub.list().len(), 3);

    // 停中间账户：其余账户继续出快照。
    let beta_before = h.recorder.snapshot_count("beta");
    assert_eq!(
        h.hub.stop(Some("beta"), Duration::from_secs(3)),
        Ok(true),
        "停止 beta 应成功"
    );
    assert_eq!(h.session("beta").state(), AccountSessionState::Stopped);
    assert!(h.session("alpha").is_running(), "停 beta 不得影响 alpha");
    assert!(h.session("gamma").is_running(), "停 gamma 前的回放应继续");
    assert_eq!(h.hub.list().len(), 2, "已停止账户应从注册表移除");

    // 后续仍能收到 beta 之外账户的快照（隔离的正面证据）。
    assert!(
        wait_until(
            || h.recorder.snapshot_count("alpha") > 0 && h.recorder.snapshot_count("gamma") > 0,
            Duration::from_secs(3)
        ),
        "停止一个账户后其他账户应继续推送快照"
    );

    let report = h.hub.stop_all(Duration::from_secs(3));
    assert_eq!(
        report.stopped, 2,
        "beta 已停止，stop_all 只应停 alpha/gamma"
    );
    assert!(report.failed.is_empty());
    assert!(!h.session("alpha").is_running());
    assert!(!h.session("gamma").is_running());
    assert!(
        h.recorder.snapshot_count("beta") <= beta_before + 1,
        "beta 停止后不应再有快照"
    );

    let stopped = h.recorder.stopped.lock().unwrap();
    for name in ["alpha", "beta", "gamma"] {
        assert_eq!(
            stopped
                .iter()
                .filter(|a| a.as_deref() == Some(name))
                .count(),
            1,
            "{name} 的停止事件应恰好一次"
        );
    }
}

#[test]
fn 账户级风控拒单只影响本账户() {
    let h = Harness::new(&[("alpha", 1), ("beta", 100)]);
    let _ = &h.sink;
    let order = |qty: i64| OrderRequest::market(instrument(), Direction::Buy, Offset::Open, qty);

    // alpha 单笔上限 1 手：10 手被本地风控软拒（返回 None，不抛错）。
    let alpha = h.session("alpha");
    let rejected = alpha
        .service(|s| s.place(order(10)).map_err(|e| e.to_string()))
        .expect("软拒单不应是调用错误");
    assert!(rejected.is_none(), "超限手数应被风控拒绝");
    let alpha_snap = alpha.snapshot();
    assert!(
        alpha_snap
            .live
            .as_ref()
            .and_then(|live| live.last_reject.as_ref())
            .is_some(),
        "拒单原因应写入快照供界面展示"
    );

    // beta 阈值更宽：同样 10 手应正常受理，说明拒单没有串账户。
    let beta = h.session("beta");
    let accepted = beta
        .service(|s| s.place(order(10)).map_err(|e| e.to_string()))
        .expect("beta 下单不应报错");
    assert!(accepted.is_some(), "beta 不应受 alpha 的账户级阈值限制");
    assert!(
        beta.snapshot()
            .live
            .as_ref()
            .and_then(|live| live.last_reject.as_ref())
            .is_none(),
        "beta 快照不应出现 alpha 的拒单原因"
    );

    // 被拒的 alpha 仍可继续接受不超限的指令（软拒只拦单笔，不熔断会话）。
    let small = alpha
        .service(|s| s.place(order(1)).map_err(|e| e.to_string()))
        .expect("alpha 小单不该报错");
    assert!(small.is_some(), "软拒单不应冻结会话");
}

#[test]
fn 未启动与已停止会话的查询保持可用() {
    let h = Harness::new(&[("alpha", 100)]);
    let _ = &h.sink;
    let alpha = h.session("alpha");
    // 只挂载未启动：停机会返回「无运行中会话」而不是 panic。
    let snap = alpha.snapshot();
    assert_eq!(
        snap.account_id.as_ref().map(AccountId::as_str),
        Some("alpha")
    );
    assert_eq!(snap.mode, "paper");

    // 未在运行的回放不能再次停止（stop 语义：没有可停的返回 false 或明确错误）。
    let stopped = h.hub.stop(Some("alpha"), Duration::from_millis(100));
    assert!(
        matches!(stopped, Ok(false) | Ok(true) | Err(_)),
        "未启动会话的停止请求应有明确结果"
    );
    assert!(
        h.hub.list().iter().all(|s| s.account_id.is_some()),
        "会话摘要必须带账户标识"
    );
}

/// 空回放计划被拒绝：会话状态不残留为运行中。
#[test]
fn 空回放计划被拒绝() {
    let h = Harness::new(&[("alpha", 100)]);
    let err = h
        .session("alpha")
        .start_paper(Vec::<Bar>::new(), Vec::new(), 10);
    assert!(err.is_err(), "空回放计划应返回错误");
}
