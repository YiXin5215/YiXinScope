//! P3 群组下单集成测试：等价性、不可用账户排除、软拒单、整组撤单与聚合视图。
//!
//! 等价性（方案 §13 3.9）用两个独立骨架对拍：同一批行情下，群组单拆出的子单
//! 与逐户手动单应得到相同的持仓与成交结果。

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use yixin_core::group::{AllocationPolicy, GroupOrderRequest};
use yixin_core::{
    AccountId, Bar, Direction, InstrumentId, Money, Offset, OrderRequest, OrderStatus, Price,
};
use yixin_data::InstrumentSpecs;
use yixin_scope_app::{GroupOrderState, GroupProgress};
use yixin_scope_engine::LiveConfig;
use yixin_scope_mod_multi_account::{
    AccountSession, GroupFanOut, GroupTracker, MultiAccountService, SinkCell, aggregate,
};
use yixin_scope_mod_strategy_trading::{SessionSlot, TradingService};
use yixin_scope_risk::RiskLimits;

fn instrument() -> InstrumentId {
    "SHFE.rb2601".parse().unwrap()
}

/// 连续 n 根同价 bar：模拟盘撮合由 bar 驱动，市价单在下一根即成交。
fn bars(n: usize) -> Vec<Bar> {
    let day = chrono::NaiveDate::from_ymd_opt(2026, 12, 11).unwrap();
    (0..n)
        .map(|i| Bar {
            instrument: instrument(),
            trading_day: day,
            dt: day.and_hms_opt(9, 1, 0).unwrap() + chrono::Duration::minutes(i as i64),
            open: Price(3000),
            high: Price(3001),
            low: Price(2999),
            close: Price(3000),
            volume: (i as i64 + 1) * 10,
            open_interest: 1000,
            limit_up: None,
            limit_down: None,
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

fn account(raw: &str) -> AccountId {
    AccountId::new(raw).unwrap()
}

fn group_request(policy: AllocationPolicy, accounts: &[&str], total: i64) -> GroupOrderRequest {
    GroupOrderRequest {
        instrument: instrument(),
        direction: Direction::Buy,
        offset: Offset::Open,
        // 市价单：模拟盘按盘口即时成交，避免高限价占用过多保证金。
        price: None,
        order_type: yixin_core::OrderType::Market,
        accounts: accounts.iter().map(|a| account(a)).collect(),
        policy,
        total_qty: Some(total),
        per_account: None,
        target_positions: None,
        group_tag: format!("grp-{}", accounts.join("-")),
    }
}

/// 测试骨架：每个账户一个模拟会话，统一启动与收尾。
struct Fixture {
    hub: MultiAccountService,
    sessions: Vec<Arc<AccountSession>>,
}

impl Fixture {
    fn new(accounts: &[(&str, i64)]) -> Self {
        let sink = SinkCell::new();
        let hub = MultiAccountService::new();
        let sessions = accounts
            .iter()
            .map(|(name, max_qty)| {
                let config = LiveConfig {
                    risk: Some(limits(*max_qty)),
                    ..LiveConfig::default()
                };
                let service =
                    TradingService::paper(config, Arc::new(InstrumentSpecs::new())).unwrap();
                let slot: SessionSlot = Arc::new(Mutex::new(Some(service)));
                let session = AccountSession::attach(
                    Some(account(name)),
                    slot,
                    Arc::new(AtomicBool::new(false)),
                    sink.clone(),
                    vec![instrument()],
                )
                .unwrap();
                hub.install(session.clone()).unwrap();
                session
            })
            .collect();
        Fixture { hub, sessions }
    }

    fn session(&self, name: &str) -> Arc<AccountSession> {
        self.sessions
            .iter()
            .find(|s| s.account().map(AccountId::as_str) == Some(name))
            .cloned()
            .unwrap_or_else(|| panic!("未注册账户 {name}"))
    }

    fn start_all(&self, count: usize, interval_ms: u64) {
        for s in &self.sessions {
            s.start_paper(bars(count), Vec::new(), interval_ms)
                .expect("启动回放");
        }
    }

    /// 等所有会话都产生资金快照：群组预检与分配都依赖它。
    fn wait_live(&self) {
        assert!(
            wait_until(
                || self
                    .hub
                    .all_sessions()
                    .iter()
                    .all(|s| s.snapshot().live.is_some()),
                Duration::from_secs(5)
            ),
            "会话应在上限内产生资金快照"
        );
    }

    fn stop_all(&self) {
        self.hub.stop_all(Duration::from_secs(3));
    }

    /// 账户净持仓（多头为正、空头为负）。
    fn net_lots(&self, name: &str) -> i64 {
        self.session(name)
            .snapshot()
            .live
            .map(|live| {
                live.positions
                    .iter()
                    .map(|p| {
                        let qty = p.today_qty + p.yesterday_qty;
                        match p.side {
                            yixin_core::Side::Long => qty,
                            yixin_core::Side::Short => -qty,
                        }
                    })
                    .sum()
            })
            .unwrap_or(0)
    }

    fn order_status(&self, name: &str, id: u64) -> Option<OrderStatus> {
        self.session(name)
            .snapshot()
            .live
            .and_then(|live| live.orders.into_iter().find(|o| o.id == id))
            .map(|o| o.status)
    }
}

/// 成功提交的子单手数合计（拒绝与 0 手份额不计）。
fn submitted_qty(report: &GroupProgress) -> i64 {
    report
        .children
        .iter()
        .filter(|c| c.order_id.is_some())
        .map(|c| c.qty)
        .sum()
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
fn 群组单与逐户手动单的成交结果一致() {
    let grouped = Fixture::new(&[("alpha", 100), ("beta", 100), ("gamma", 100)]);
    let manual = Fixture::new(&[("alpha", 100), ("beta", 100), ("gamma", 100)]);
    grouped.start_all(200, 50);
    manual.start_all(200, 50);
    grouped.wait_live();
    manual.wait_live();

    let tracker = GroupTracker::new();
    let req = group_request(AllocationPolicy::EqualLots, &["alpha", "beta", "gamma"], 6);
    let tag = req.group_tag.clone();
    let report = GroupFanOut::new(&grouped.hub)
        .with_tracker(&tracker)
        .submit(req)
        .expect("群组单应提交成功");
    assert_eq!(report.total_qty, 6, "等手数分配总额守恒");
    assert_eq!(submitted_qty(&report), 6);
    assert!(
        report.children.iter().all(|c| c.qty == 2),
        "6 手分 3 户各 2 手"
    );

    // 对照：逐户手动单，手数与群组子单一一对应。
    let mut manual_ids = Vec::new();
    for name in ["alpha", "beta", "gamma"] {
        let id = manual
            .session(name)
            .service(|s| {
                s.place(OrderRequest::market(
                    instrument(),
                    Direction::Buy,
                    Offset::Open,
                    2,
                ))
                .map_err(|e| e.to_string())
            })
            .expect("手动下单不应报错")
            .expect("手动下单不应被风控拒绝");
        manual_ids.push((name, id));
    }

    // 等两侧都成交到 2 手。
    assert!(
        wait_until(
            || {
                ["alpha", "beta", "gamma"]
                    .iter()
                    .all(|n| grouped.net_lots(n) == 2 && manual.net_lots(n) == 2)
            },
            Duration::from_secs(5),
        ),
        "群组单与手动单都应在回放内成交"
    );

    for name in ["alpha", "beta", "gamma"] {
        assert_eq!(
            grouped.net_lots(name),
            manual.net_lots(name),
            "{name} 的持仓应与逐户手动单一致"
        );
        let group_id = report
            .children
            .iter()
            .find(|c| c.account.as_str() == name)
            .and_then(|c| c.order_id)
            .expect("子单应有委托号");
        assert_eq!(
            grouped.order_status(name, group_id),
            manual.order_status(name, {
                manual_ids
                    .iter()
                    .find(|(n, _)| *n == name)
                    .map(|(_, id)| *id)
                    .unwrap()
            }),
            "{name} 的委托终态应与手动单一致"
        );
    }

    // 父单进度：全部成交后折算为 filled，成交总量等于计划总量。
    assert!(
        wait_until(
            || tracker
                .progress(&grouped.hub, &tag)
                .is_some_and(|p| p.state == GroupOrderState::Filled),
            Duration::from_secs(3)
        ),
        "全部子单成交后父单应变为 filled"
    );
    let progress = tracker.progress(&grouped.hub, &tag).unwrap();
    assert_eq!(progress.filled_qty, 6);

    grouped.stop_all();
    manual.stop_all();
}

#[test]
fn 不可用账户被排除且手数不流失() {
    let fx = Fixture::new(&[("alpha", 100), ("beta", 100), ("gamma", 100)]);
    fx.start_all(200, 20);
    fx.wait_live();
    // gamma 回放结束/被停止：会话退出注册表，预检应拒绝且不参与分配。
    assert!(
        fx.hub
            .stop(Some("gamma"), Duration::from_secs(3))
            .unwrap_or(false),
        "停止 gamma 应成功"
    );
    assert!(!fx.session("gamma").is_running());

    let report = GroupFanOut::new(&fx.hub)
        .submit(group_request(
            AllocationPolicy::EqualLots,
            &["alpha", "beta", "gamma"],
            4,
        ))
        .expect("部分账户不可用不应让整批失败");

    let gamma = report
        .children
        .iter()
        .find(|c| c.account.as_str() == "gamma")
        .expect("不可用账户应出现在子单里");
    assert_eq!(gamma.state, GroupOrderState::Rejected);
    assert!(
        gamma
            .reason
            .as_deref()
            .unwrap_or_default()
            .contains("未接入"),
        "拒绝原因应说明账户未接入：{:?}",
        gamma.reason
    );
    assert_eq!(report.total_qty, 4, "4 手应全部分给可用账户");
    assert_eq!(submitted_qty(&report), 4);
    for name in ["alpha", "beta"] {
        let child = report
            .children
            .iter()
            .find(|c| c.account.as_str() == name)
            .unwrap();
        assert_eq!(child.state, GroupOrderState::Working);
        assert_eq!(child.qty, 2, "剩余账户应均分 4 手");
    }

    fx.stop_all();
}

#[test]
fn 账户软拒单只拒绝该子单() {
    let fx = Fixture::new(&[("alpha", 1), ("beta", 100)]);
    fx.start_all(200, 20);
    fx.wait_live();

    let report = GroupFanOut::new(&fx.hub)
        .submit(group_request(
            AllocationPolicy::EqualLots,
            &["alpha", "beta"],
            4,
        ))
        .expect("软拒单不应是调用错误");

    let alpha = report
        .children
        .iter()
        .find(|c| c.account.as_str() == "alpha")
        .unwrap();
    assert_eq!(alpha.state, GroupOrderState::Rejected, "超限账户子单被拒");
    assert!(alpha.order_id.is_none());
    assert!(alpha.reason.is_some(), "应记录软拒单原因");
    let beta = report
        .children
        .iter()
        .find(|c| c.account.as_str() == "beta")
        .unwrap();
    assert_eq!(beta.state, GroupOrderState::Working, "其他账户照常提交");
    assert_eq!(submitted_qty(&report), 2, "只统计成功子单");
    assert_eq!(
        report.state,
        GroupOrderState::Working,
        "有成功子单即为工作中"
    );
    assert!(
        fx.session("alpha")
            .snapshot()
            .live
            .and_then(|live| live.last_reject)
            .is_some(),
        "被拒账户快照应带拒单原因"
    );

    fx.stop_all();
}

#[test]
fn 整组撤单撤销全部活动子单() {
    let fx = Fixture::new(&[("alpha", 100), ("beta", 100)]);
    fx.start_all(200, 20);
    fx.wait_live();

    let tracker = GroupTracker::new();
    let mut req = group_request(AllocationPolicy::EqualLots, &["alpha", "beta"], 2);
    // 低于盘口（2999~3001）的限价买单不会成交，便于验证撤单；
    // 同时别离最新价太远，否则会撞上「限价偏离最新价」风控而变成软拒单。
    req.order_type = yixin_core::OrderType::Limit;
    req.price = Some(Price(2_990));
    let tag = req.group_tag.clone();
    let report = GroupFanOut::new(&fx.hub)
        .with_tracker(&tracker)
        .submit(req)
        .expect("挂单应提交成功");
    assert_eq!(submitted_qty(&report), 2);

    let ids: Vec<(String, u64)> = report
        .children
        .iter()
        .filter_map(|c| c.order_id.map(|id| (c.account.as_str().to_string(), id)))
        .collect();
    assert!(
        wait_until(
            || ids
                .iter()
                .all(|(name, id)| fx.order_status(name, *id).is_some_and(|s| s.is_active())),
            Duration::from_secs(3)
        ),
        "子单应处于活动状态"
    );

    let cancel = tracker.cancel(&fx.hub, &tag).expect("整组撤单应成功");
    assert_eq!(cancel.canceled, 2, "两个活动子单都应发出撤单");
    assert!(
        cancel.failed.is_empty(),
        "撤单失败明细：{:?}",
        cancel.failed
    );

    assert!(
        wait_until(
            || tracker
                .progress(&fx.hub, &tag)
                .is_some_and(|p| p.state == GroupOrderState::Cancelled),
            Duration::from_secs(3)
        ),
        "全部子单撤销后父单应为 canceled"
    );
    for (name, id) in ids {
        assert_eq!(
            fx.order_status(&name, id),
            Some(OrderStatus::Canceled),
            "{name} 的子单应已撤销"
        );
    }

    fx.stop_all();
}

#[test]
fn 聚合视图求和与账户数一致() {
    let fx = Fixture::new(&[("alpha", 100), ("beta", 100), ("gamma", 100)]);
    fx.start_all(200, 20);
    fx.wait_live();

    let snap = aggregate(&fx.hub);
    assert_eq!(snap.accounts.len(), 3);
    let equity: Money = snap
        .accounts
        .iter()
        .fold(Money::ZERO, |acc, row| acc + row.equity);
    assert_eq!(snap.equity, equity, "总权益应等于各账户权益之和");
    assert!(snap.equity > Money::ZERO, "模拟盘初始权益应为正");
    assert!(snap.risk_ratio_pct >= 0.0, "占用率不应为负");

    fx.stop_all();
    assert!(
        aggregate(&fx.hub).accounts.is_empty(),
        "全部会话停止后聚合应为空"
    );
}

#[test]
fn 同一标签不允许并发提交() {
    let tracker = GroupTracker::new();
    tracker.reserve("grp-dup").expect("首次预占应成功");
    assert!(tracker.reserve("grp-dup").is_err(), "重复预占应报错");
    tracker.release("grp-dup");
    tracker.reserve("grp-dup").expect("释放后可再次预占");
}
