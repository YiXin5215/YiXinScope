//! 共享行情枢纽：同一前置组的多个账户只建立一条行情连接。
//!
//! - 分组键 =（行情前置列表, 券商, 生产/仿真环境）：环境不同的账户不会互相
//!   复用连接，避免把仿真行情送进实盘账户；
//! - 订阅按合约引用计数：并集订阅，最后一个使用者退订时才真正退订；
//! - tick 扇出到每账户独立的有界队列：某个账户消费慢不会拖垮其他账户；
//! - 行情凭据捐赠：用组内一个账户的行情账号登录，失败或断线后按顺序切换；
//! - 行情录制：同组只让一个账户写 K 线，避免同一根 bar 被重复写 N 份。

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender, TrySendError};
use serde::Serialize;
use yixin_scope_app::error::{AppError, AppResult};
use yixin_core::{AccountId, InstrumentId, SpecSource, Tick, TradingCalendar};
use yixin_scope_gateway_ctp::{CtpMdConfig, MdGateway};

use crate::sink::SinkCell;

/// 行情连接抽象：真实实现是 [`MdGateway`]，测试用假实现模拟断线与重连。
pub trait MdLink: Send + Sync {
    fn start(&self) -> Result<(), String>;
    fn subscribe(&self, instruments: &[InstrumentId]) -> Result<(), String>;
    fn unsubscribe(&self, instruments: &[InstrumentId]) -> Result<(), String>;
    fn stop(&self);
}

impl MdLink for MdGateway {
    fn start(&self) -> Result<(), String> {
        MdGateway::start(self).map_err(|e| e.to_string())
    }

    fn subscribe(&self, instruments: &[InstrumentId]) -> Result<(), String> {
        MdGateway::subscribe(self, instruments).map_err(|e| e.to_string())
    }

    fn unsubscribe(&self, instruments: &[InstrumentId]) -> Result<(), String> {
        MdGateway::unsubscribe(self, instruments)
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    fn stop(&self) {
        MdGateway::stop(self);
    }
}

/// 行情连接工厂：生产用 [`default_md_factory`]，测试注入假实现。
///
/// 第二个参数是行情链路归属的交易节点：`None` 表示主控本机直连，
/// `Some(id)` 表示由该节点登录柜台并回传 tick。
pub type MdFactory =
    Arc<dyn Fn(CtpMdConfig, Option<String>) -> (Box<dyn MdLink>, Receiver<Tick>) + Send + Sync>;

/// 用真实 CTP 行情网关构造工厂。
pub fn default_md_factory(specs: Arc<dyn SpecSource>, calendar: TradingCalendar) -> MdFactory {
    Arc::new(move |cfg, _node| {
        let (gateway, ticks) = MdGateway::new(cfg, specs.clone(), calendar.clone());
        (Box::new(gateway) as Box<dyn MdLink>, ticks)
    })
}

/// 一个账户接入共享行情的参数。
#[derive(Clone)]
pub struct MdAttachConfig {
    pub fronts: Vec<String>,
    pub broker_id: String,
    pub user_id: String,
    pub password: String,
    /// 已按前置组算好的行情流目录。
    pub flow_path: PathBuf,
    pub production_mode: bool,
    pub drop_stale_ticks: bool,
    pub instruments: Vec<InstrumentId>,
    /// 本账户是否具备行情落盘资格（组内只选一个实际录制）。
    pub record_market_data: bool,
    /// 是否为配置指定的行情凭据捐赠账户（优先用它登录）。
    pub prefer_donor: bool,
    /// 所属交易节点；`None` 表示主控本机直连柜台。
    pub node: Option<String>,
}

/// 接入结果：tick 接收端 + 录制资格标志 + 丢弃计数。
pub struct MdSubscription {
    pub ticks: Receiver<Tick>,
    /// 组内唯一的录制者标志：中途可能变化（录制者退出后转交给别人）。
    pub recorder: Arc<AtomicBool>,
    /// 队列满被丢弃的 tick 数（消费过慢的诊断依据）。
    pub dropped: Arc<AtomicU64>,
}

/// 行情组诊断信息（界面「行情诊断」与测试断言使用）。
#[derive(Debug, Clone, Serialize, ts_rs::TS)]
pub struct MdGroupInfo {
    pub fronts: String,
    pub broker_id: String,
    pub production_mode: bool,
    pub accounts: Vec<AccountId>,
    pub donor: Option<AccountId>,
    pub instruments: usize,
    pub restarts: u32,
    pub dropped: u64,
}

/// 分组键：前置列表 + 券商 + 环境 + 节点。
///
/// 节点必须进键：同一券商的两个账户如果分处两台机器、各走独立出口，
/// 共用一条行情连接就又把出口合并回去了。
#[derive(Debug, Clone, PartialEq, Eq)]
struct GroupKey {
    fronts: String,
    broker_id: String,
    production_mode: bool,
    node: Option<String>,
}

impl GroupKey {
    fn new(cfg: &MdAttachConfig) -> Self {
        let fronts: Vec<String> = cfg
            .fronts
            .iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        GroupKey {
            fronts: fronts.join(","),
            broker_id: cfg.broker_id.trim().to_string(),
            production_mode: cfg.production_mode,
            node: cfg
                .node
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
        }
    }
}

struct Member {
    account: AccountId,
    user_id: String,
    password: String,
    instruments: Vec<InstrumentId>,
    record_capable: bool,
    recorder: Arc<AtomicBool>,
    tx: Sender<Tick>,
    dropped: Arc<AtomicU64>,
}

struct GroupState {
    key: GroupKey,
    fronts: Vec<String>,
    broker_id: String,
    production_mode: bool,
    drop_stale_ticks: bool,
    flow_path: PathBuf,
    node: Option<String>,
    members: Vec<Member>,
    refcounts: BTreeMap<InstrumentId, usize>,
    donor: usize,
    gateway: Option<Box<dyn MdLink>>,
    stop: Arc<AtomicBool>,
    pump: Option<JoinHandle<()>>,
    restarts: u32,
}

impl GroupState {
    fn new(key: GroupKey, cfg: &MdAttachConfig) -> Self {
        GroupState {
            fronts: cfg
                .fronts
                .iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect(),
            broker_id: cfg.broker_id.trim().to_string(),
            production_mode: cfg.production_mode,
            drop_stale_ticks: cfg.drop_stale_ticks,
            flow_path: cfg.flow_path.clone(),
            node: key.node.clone(),
            key,
            members: Vec::new(),
            refcounts: BTreeMap::new(),
            donor: 0,
            gateway: None,
            stop: Arc::new(AtomicBool::new(false)),
            pump: None,
            restarts: 0,
        }
    }

    /// 组合当前需要的订阅并集。
    fn instruments(&self) -> Vec<InstrumentId> {
        self.refcounts.keys().cloned().collect()
    }

    fn total_dropped(&self) -> u64 {
        self.members
            .iter()
            .map(|m| m.dropped.load(Ordering::Relaxed))
            .sum()
    }

    /// 录制者选举：第一个具备资格的成员写盘，其余只驱动本账户引擎。
    fn elect_recorder(&self) {
        let chosen = self
            .members
            .iter()
            .position(|m| m.record_capable)
            .unwrap_or(usize::MAX);
        for (index, member) in self.members.iter().enumerate() {
            member.recorder.store(index == chosen, Ordering::Relaxed);
        }
    }
}

#[derive(Default)]
struct Inner {
    groups: Vec<GroupState>,
}

/// 共享行情枢纽。
pub struct SharedMdHub {
    capacity: usize,
    factory: MdFactory,
    sink: Arc<SinkCell>,
    inner: Mutex<Inner>,
}

impl SharedMdHub {
    /// 生产构造：网关按前置组共享一份，队列容量来自 `[multi_account].tick_queue`。
    pub fn new(
        specs: Arc<dyn SpecSource>,
        calendar: TradingCalendar,
        capacity: usize,
        sink: Arc<SinkCell>,
    ) -> Arc<Self> {
        Self::with_factory(default_md_factory(specs, calendar), capacity, sink)
    }

    /// 测试/替换实现构造。
    pub fn with_factory(factory: MdFactory, capacity: usize, sink: Arc<SinkCell>) -> Arc<Self> {
        Arc::new(SharedMdHub {
            capacity: capacity.max(1),
            factory,
            sink,
            inner: Mutex::new(Inner::default()),
        })
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Inner>, String> {
        self.inner
            .lock()
            .map_err(|_| "行情枢纽状态损坏（锁中毒）".to_string())
    }

    /// 账户接入共享行情：必要时启动组内网关，返回该账户的 tick 接收端。
    pub fn attach(
        self: &Arc<Self>,
        account: AccountId,
        cfg: MdAttachConfig,
    ) -> AppResult<MdSubscription> {
        let instruments: Vec<InstrumentId> = cfg
            .instruments
            .iter()
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if instruments.is_empty() {
            return Err(AppError::Config(format!(
                "账户 {account} 的行情订阅清单为空"
            )));
        }
        let key = GroupKey::new(&cfg);
        let (tx, ticks) = crossbeam_channel::bounded(self.capacity);
        let recorder = Arc::new(AtomicBool::new(false));
        let dropped = Arc::new(AtomicU64::new(0));

        let mut inner = self.lock().map_err(|e| AppError::Config(e))?;
        // 同一账户不能同时接入两个组：会让一个会话收到两份行情。
        if let Some(existing) = inner
            .groups
            .iter()
            .find(|g| g.members.iter().any(|m| m.account == account))
        {
            return Err(AppError::Config(format!(
                "账户 {account} 已接入行情组 {}，不能重复接入",
                existing.key.fronts
            )));
        }
        let index = match inner.groups.iter().position(|g| g.key == key) {
            Some(index) => index,
            None => {
                inner.groups.push(GroupState::new(key.clone(), &cfg));
                inner.groups.len() - 1
            }
        };
        let group = &mut inner.groups[index];
        // 引用计数：只有从 0 变 1 的合约需要真正订阅。
        let mut newly = Vec::new();
        for instrument in &instruments {
            let count = group.refcounts.entry(instrument.clone()).or_insert(0);
            *count += 1;
            if *count == 1 {
                newly.push(instrument.clone());
            }
        }
        group.members.push(Member {
            account: account.clone(),
            user_id: cfg.user_id.clone(),
            password: cfg.password.clone(),
            instruments: instruments.clone(),
            record_capable: cfg.record_market_data,
            recorder: recorder.clone(),
            tx,
            dropped: dropped.clone(),
        });
        if cfg.prefer_donor
            && let Some(pos) = group.members.iter().position(|m| m.account == account)
        {
            group.donor = pos;
        }
        if group.gateway.is_some() {
            let gw = group.gateway.as_ref().expect("已判空");
            if let Err(e) = gw.subscribe(&newly) {
                // 增量订阅失败：撤销刚登记的成员，避免界面显示已接入却收不到行情。
                let removed = group.members.pop();
                for instrument in &instruments {
                    if let Some(count) = group.refcounts.get_mut(instrument) {
                        *count = count.saturating_sub(1);
                        if *count == 0 {
                            group.refcounts.remove(instrument);
                        }
                    }
                }
                group.elect_recorder();
                drop(removed);
                return Err(AppError::Config(format!("行情订阅失败：{e}")));
            }
        } else if let Err(e) = self.start_group(group) {
            // 首次启动失败：回滚成员与引用计数。
            group.members.pop();
            for instrument in &instruments {
                if let Some(count) = group.refcounts.get_mut(instrument) {
                    *count = count.saturating_sub(1);
                    if *count == 0 {
                        group.refcounts.remove(instrument);
                    }
                }
            }
            let empty = group.members.is_empty();
            drop(inner);
            if empty {
                self.remove_group(&key);
            }
            return Err(AppError::Config(format!("行情网关启动失败：{e}")));
        }
        group.elect_recorder();
        let ticks = ticks;
        drop(inner);
        Ok(MdSubscription {
            ticks,
            recorder,
            dropped,
        })
    }

    /// 账户退出：退订不再被使用的合约；组内无人时关闭网关。
    pub fn detach(self: &Arc<Self>, account: &AccountId) {
        let Ok(mut inner) = self.lock() else {
            return;
        };
        let Some(index) = inner
            .groups
            .iter()
            .position(|g| g.members.iter().any(|m| m.account == *account))
        else {
            return;
        };
        let key = inner.groups[index].key.clone();
        let group = &mut inner.groups[index];
        let Some(pos) = group.members.iter().position(|m| m.account == *account) else {
            return;
        };
        let member = group.members.remove(pos);
        let mut released = Vec::new();
        for instrument in &member.instruments {
            if let Some(count) = group.refcounts.get_mut(instrument) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    group.refcounts.remove(instrument);
                    released.push(instrument.clone());
                }
            }
        }
        if let Some(gateway) = group.gateway.as_ref()
            && !released.is_empty()
        {
            let _ = gateway.unsubscribe(&released);
        }
        if pos < group.donor {
            group.donor = group.donor.saturating_sub(1);
        }
        if group.members.is_empty() {
            group.stop.store(true, Ordering::SeqCst);
            if let Some(gateway) = group.gateway.take() {
                gateway.stop();
            }
            let pump = group.pump.take();
            drop(inner);
            self.remove_group(&key);
            // 不 join：泵线程 200ms 内自行退出，避免持锁等待。
            drop(pump);
            return;
        }
        group.elect_recorder();
    }

    /// 更新账户的订阅清单（品种页勾选变化时调用）。
    pub fn set_instruments(
        self: &Arc<Self>,
        account: &AccountId,
        instruments: &[InstrumentId],
    ) -> Result<(), String> {
        let wanted: BTreeSet<InstrumentId> = instruments.iter().cloned().collect();
        let mut inner = self.lock()?;
        let Some(group) = inner
            .groups
            .iter_mut()
            .find(|g| g.members.iter().any(|m| m.account == *account))
        else {
            return Err(format!("账户 {account} 未接入共享行情"));
        };
        let Some(member) = group.members.iter_mut().find(|m| m.account == *account) else {
            return Err(format!("账户 {account} 未接入共享行情"));
        };
        let old: BTreeSet<InstrumentId> = member.instruments.iter().cloned().collect();
        let added: Vec<InstrumentId> = wanted.difference(&old).cloned().collect();
        let removed: Vec<InstrumentId> = old.difference(&wanted).cloned().collect();
        member.instruments = wanted.iter().cloned().collect();
        let mut newly = Vec::new();
        for instrument in &added {
            let count = group.refcounts.entry(instrument.clone()).or_insert(0);
            *count += 1;
            if *count == 1 {
                newly.push(instrument.clone());
            }
        }
        let mut released = Vec::new();
        for instrument in &removed {
            if let Some(count) = group.refcounts.get_mut(instrument) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    group.refcounts.remove(instrument);
                    released.push(instrument.clone());
                }
            }
        }
        if let Some(gateway) = group.gateway.as_ref() {
            if !newly.is_empty() {
                gateway.subscribe(&newly)?;
            }
            if !released.is_empty() {
                let _ = gateway.unsubscribe(&released);
            }
        }
        Ok(())
    }

    /// 关闭全部行情连接（退出程序/停止全部会话）。
    pub fn stop_all(self: &Arc<Self>) {
        let Ok(mut inner) = self.lock() else {
            return;
        };
        for group in inner.groups.drain(..) {
            group.stop.store(true, Ordering::SeqCst);
            if let Some(gateway) = group.gateway.as_ref() {
                gateway.stop();
            }
        }
    }

    /// 行情组诊断快照（界面展示与测试断言）。
    pub fn groups(&self) -> Vec<MdGroupInfo> {
        let Ok(inner) = self.lock() else {
            return Vec::new();
        };
        inner
            .groups
            .iter()
            .map(|g| MdGroupInfo {
                fronts: g.key.fronts.clone(),
                broker_id: g.key.broker_id.clone(),
                production_mode: g.key.production_mode,
                accounts: g.members.iter().map(|m| m.account.clone()).collect(),
                donor: g.members.get(g.donor).map(|m| m.account.clone()),
                instruments: g.refcounts.len(),
                restarts: g.restarts,
                dropped: g.total_dropped(),
            })
            .collect()
    }

    pub fn group_count(&self) -> usize {
        self.lock().map(|g| g.groups.len()).unwrap_or(0)
    }

    /// 某前置组的订阅合约数（测试与诊断）：只按前置地址匹配，
    /// 因为调用方通常只知道前置，拿不到券商与环境。
    pub fn subscribe_count(&self, fronts: &[String]) -> usize {
        let fronts = fronts
            .iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(",");
        self.lock()
            .ok()
            .and_then(|g| {
                g.groups
                    .iter()
                    .find(|x| x.key.fronts == fronts)
                    .map(|x| x.refcounts.len())
            })
            .unwrap_or(0)
    }

    fn remove_group(&self, key: &GroupKey) {
        if let Ok(mut inner) = self.lock() {
            inner.groups.retain(|g| g.key != *key);
        }
    }

    /// 用组内指定成员（捐赠者）的凭据建链。调用方必须已持有枢纽锁。
    fn make_link(
        &self,
        group: &GroupState,
        donor: usize,
    ) -> Result<(Box<dyn MdLink>, Receiver<Tick>), String> {
        let member = group
            .members
            .get(donor)
            .ok_or_else(|| "行情组没有可用成员".to_string())?;
        let cfg = CtpMdConfig {
            front_addrs: group.fronts.clone(),
            broker_id: group.broker_id.clone(),
            user_id: member.user_id.clone(),
            password: member.password.clone(),
            flow_path: group.flow_path.to_string_lossy().into_owned(),
            production_mode: group.production_mode,
            // 首次建链即带并集订阅，登录成功后网关自行订阅。
            instruments: group.instruments(),
            drop_stale_ticks: group.drop_stale_ticks,
        };
        Ok((self.factory)(cfg, group.node.clone()))
    }

    /// 启动组内网关：优先捐赠账户，失败按成员顺序轮换。
    fn start_group(self: &Arc<Self>, group: &mut GroupState) -> Result<(), String> {
        let count = group.members.len();
        let mut last_error = None;
        for offset in 0..count {
            let index = (group.donor + offset) % count;
            match self.make_link(group, index) {
                Ok((link, ticks)) => match link.start() {
                    Ok(()) => {
                        group.donor = index;
                        group.gateway = Some(link);
                        group.restarts += 1;
                        group.pump = Some(spawn_pump(Arc::clone(self), group.key.clone(), ticks));
                        return Ok(());
                    }
                    Err(e) => {
                        link.stop();
                        last_error = Some(e);
                    }
                },
                Err(e) => last_error = Some(e),
            }
        }
        Err(last_error.unwrap_or_else(|| "行情组没有可用凭据".into()))
    }

    /// 组是否已被要求停止（组被解散时也视为停止）。
    fn is_stopped(&self, key: &GroupKey) -> bool {
        self.lock()
            .ok()
            .and_then(|inner| {
                inner
                    .groups
                    .iter()
                    .find(|g| g.key == *key)
                    .map(|g| g.stop.load(Ordering::SeqCst))
            })
            .unwrap_or(true)
    }

    /// tick 扇出：逐成员投递到有界队列，慢消费者只影响自己。
    fn fan_out(&self, key: &GroupKey, tick: Tick) {
        let Ok(inner) = self.lock() else {
            return;
        };
        let Some(group) = inner.groups.iter().find(|g| g.key == *key) else {
            return;
        };
        for member in &group.members {
            match member.tx.try_send(tick.clone()) {
                Ok(()) => {}
                Err(TrySendError::Full(_)) => {
                    let dropped = member.dropped.fetch_add(1, Ordering::Relaxed) + 1;
                    if dropped % 2000 == 0 {
                        tracing::warn!(
                            account = %member.account,
                            dropped,
                            "行情队列已满，tick 被丢弃"
                        );
                    }
                }
                Err(TrySendError::Disconnected(_)) => {}
            }
        }
    }

    /// 断线重连：按成员顺序轮换捐赠凭据重建网关。
    fn rebuild(self: &Arc<Self>, key: &GroupKey) -> Result<Receiver<Tick>, String> {
        let mut inner = self.lock()?;
        let Some(group) = inner.groups.iter_mut().find(|g| g.key == *key) else {
            return Err("行情组已解散".into());
        };
        let count = group.members.len();
        if count == 0 {
            return Err("行情组已无成员".into());
        }
        let mut errors = Vec::new();
        for offset in 1..=count {
            let index = (group.donor + offset) % count;
            match self.make_link(group, index) {
                Ok((link, ticks)) => match link.start() {
                    Ok(()) => {
                        if let Some(old) = group.gateway.replace(link) {
                            old.stop();
                        }
                        group.donor = index;
                        group.restarts += 1;
                        tracing::warn!(
                            account = %group.members[index].account,
                            "行情断线，已切换凭据重建连接"
                        );
                        return Ok(ticks);
                    }
                    Err(e) => {
                        link.stop();
                        errors.push(e);
                    }
                },
                Err(e) => errors.push(e),
            }
        }
        Err(format!(
            "行情重连失败（已尝试 {count} 个凭据）：{}",
            errors.join("；")
        ))
    }

    /// 把枢纽级错误上报到当前捐赠账户。
    fn report(&self, key: &GroupKey, message: &str) {
        let account = self.lock().ok().and_then(|inner| {
            inner
                .groups
                .iter()
                .find(|g| g.key == *key)
                .and_then(|g| g.members.get(g.donor).map(|m| m.account.clone()))
        });
        self.sink.error(account.as_ref(), message);
    }
}

/// 行情泵线程：收 tick 扇出；连接断开时尝试切换凭据重连。
fn spawn_pump(hub: Arc<SharedMdHub>, key: GroupKey, mut ticks: Receiver<Tick>) -> JoinHandle<()> {
    std::thread::spawn(move || {
        loop {
            if hub.is_stopped(&key) {
                break;
            }
            match ticks.recv_timeout(Duration::from_millis(200)) {
                Ok(tick) => hub.fan_out(&key, tick),
                Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
                Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                    if hub.is_stopped(&key) {
                        break;
                    }
                    match hub.rebuild(&key) {
                        Ok(reconnected) => ticks = reconnected,
                        Err(e) => {
                            hub.report(&key, &e);
                            break;
                        }
                    }
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sink::SinkCell;
    use std::time::Instant;

    /// 假链路的共享观测面：记录每个凭据的建链/订阅/停止，供断言使用。
    #[derive(Default)]
    struct FakeShared {
        /// 每次建链尝试的 user_id（含失败项）。
        attempts: Mutex<Vec<String>>,
        /// 登录成功的 user_id，按顺序。
        started: Mutex<Vec<String>>,
        stopped: Mutex<Vec<String>>,
        /// 这些凭据登录失败（模拟凭据失效）。
        fail: Mutex<BTreeSet<String>>,
        /// 当前各凭据的 tick 发送端：测试用它喂行情 / 取走伪造断线。
        feeds: Mutex<BTreeMap<String, Arc<Mutex<Option<Sender<Tick>>>>>>,
        /// 各凭据已订阅的合约（登录时带上的 + 后续增量订阅）。
        subs: Mutex<BTreeMap<String, BTreeSet<InstrumentId>>>,
    }

    impl FakeShared {
        fn subscribe(&self, user: &str, instruments: &[InstrumentId]) {
            self.subs
                .lock()
                .unwrap()
                .entry(user.to_string())
                .or_default()
                .extend(instruments.iter().cloned());
        }

        fn unsubscribe(&self, user: &str, instruments: &[InstrumentId]) {
            if let Some(set) = self.subs.lock().unwrap().get_mut(user) {
                for instrument in instruments {
                    set.remove(instrument);
                }
            }
        }

        fn send(&self, user: &str, tick: Tick) {
            let feeds = self.feeds.lock().unwrap();
            let feed = feeds.get(user).expect("凭据没有发送端");
            if let Some(tx) = feed.lock().unwrap().as_ref() {
                let _ = tx.send(tick);
            }
        }

        /// 取走发送端模拟断线：接收端随即读到 `Disconnected`。
        fn disconnect(&self, user: &str) {
            let feeds = self.feeds.lock().unwrap();
            let feed = feeds.get(user).expect("凭据没有发送端");
            *feed.lock().unwrap() = None;
        }

        fn started(&self) -> Vec<String> {
            self.started.lock().unwrap().clone()
        }

        fn stopped(&self) -> Vec<String> {
            self.stopped.lock().unwrap().clone()
        }

        fn subscriptions(&self, user: &str) -> BTreeSet<InstrumentId> {
            self.subs
                .lock()
                .unwrap()
                .get(user)
                .cloned()
                .unwrap_or_default()
        }
    }

    struct FakeLink {
        user: String,
        instruments: Vec<InstrumentId>,
        shared: Arc<FakeShared>,
    }

    impl MdLink for FakeLink {
        fn start(&self) -> Result<(), String> {
            if self.shared.fail.lock().unwrap().contains(&self.user) {
                return Err(format!("{} 登录失败", self.user));
            }
            // 真实网关在登录成功后按配置订阅，这里同步记录。
            self.shared.subscribe(&self.user, &self.instruments);
            self.shared.started.lock().unwrap().push(self.user.clone());
            Ok(())
        }

        fn subscribe(&self, instruments: &[InstrumentId]) -> Result<(), String> {
            self.shared.subscribe(&self.user, instruments);
            Ok(())
        }

        fn unsubscribe(&self, instruments: &[InstrumentId]) -> Result<(), String> {
            self.shared.unsubscribe(&self.user, instruments);
            Ok(())
        }

        fn stop(&self) {
            self.shared.stopped.lock().unwrap().push(self.user.clone());
        }
    }

    fn fake_hub(capacity: usize) -> (Arc<SharedMdHub>, Arc<FakeShared>) {
        let shared = Arc::new(FakeShared::default());
        let state = Arc::clone(&shared);
        let factory: MdFactory = Arc::new(move |cfg: CtpMdConfig, _node: Option<String>| {
            let user = cfg.user_id.clone();
            state.attempts.lock().unwrap().push(user.clone());
            let (tx, rx) = crossbeam_channel::bounded::<Tick>(64);
            let feed = Arc::new(Mutex::new(Some(tx)));
            state.feeds.lock().unwrap().insert(user.clone(), feed);
            let link = FakeLink {
                user,
                instruments: cfg.instruments.clone(),
                shared: Arc::clone(&state),
            };
            (Box::new(link) as Box<dyn MdLink>, rx)
        });
        let hub = SharedMdHub::with_factory(factory, capacity, SinkCell::new());
        (hub, shared)
    }

    fn account(name: &str) -> AccountId {
        AccountId::new(name).unwrap()
    }

    fn attach_cfg(user: &str, donor: bool, record: bool, instruments: &[&str]) -> MdAttachConfig {
        MdAttachConfig {
            fronts: vec!["tcp://127.0.0.1:41213".into()],
            broker_id: "9999".into(),
            user_id: user.into(),
            password: format!("{user}-pwd"),
            flow_path: std::env::temp_dir().join("yixin-md-test"),
            production_mode: false,
            drop_stale_ticks: false,
            instruments: instruments
                .iter()
                .map(|s| s.parse().expect("合约代码合法"))
                .collect(),
            record_market_data: record,
            prefer_donor: donor,
            node: None,
        }
    }

    fn tick(instrument: &str) -> Tick {
        let day = chrono::NaiveDate::from_ymd_opt(2026, 12, 11).unwrap();
        Tick {
            instrument: instrument.parse().unwrap(),
            trading_day: day,
            dt: day.and_hms_opt(9, 1, 0).unwrap(),
            last: yixin_core::Price(3000),
            open: yixin_core::Price(3000),
            high: yixin_core::Price(3001),
            low: yixin_core::Price(2999),
            pre_close: yixin_core::Price(3000),
            volume: 10,
            open_interest: 100,
            bid1: None,
            ask1: None,
            limit_up: None,
            limit_down: None,
            bids: Vec::new(),
            asks: Vec::new(),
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
    fn 同前置账户共用一条连接并按并集订阅() {
        let (hub, fake) = fake_hub(32);
        let _a = hub
            .attach(
                account("acc-a"),
                attach_cfg("u1", false, true, &["SHFE.rb2601"]),
            )
            .unwrap();
        let _b = hub
            .attach(
                account("acc-b"),
                attach_cfg("u2", false, true, &["SHFE.rb2601", "SHFE.rb2605"]),
            )
            .unwrap();

        assert_eq!(hub.group_count(), 1, "同前置只应有一个行情组");
        assert_eq!(fake.started(), vec!["u1".to_string()], "只应登录一条连接");

        let groups = hub.groups();
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].accounts.len(), 2);
        assert_eq!(groups[0].instruments, 2, "订阅按并集计算");

        // 第二个账户新增的合约走增量订阅，落在同一条连接上。
        let subs = fake.subscriptions("u1");
        assert!(subs.contains(&"SHFE.rb2601".parse().unwrap()));
        assert!(subs.contains(&"SHFE.rb2605".parse().unwrap()));
        assert_eq!(hub.subscribe_count(&["tcp://127.0.0.1:41213".into()]), 2);
    }

    #[test]
    fn 退订按引用计数归零且组内无人时关闭连接() {
        let (hub, fake) = fake_hub(32);
        let _a = hub
            .attach(
                account("acc-a"),
                attach_cfg("u1", false, true, &["SHFE.rb2601"]),
            )
            .unwrap();
        let _b = hub
            .attach(
                account("acc-b"),
                attach_cfg("u2", false, true, &["SHFE.rb2601", "SHFE.rb2605"]),
            )
            .unwrap();

        // 只被 b 使用的合约立刻退订；共用的 rb2601 保留。
        hub.detach(&account("acc-b"));
        assert_eq!(hub.group_count(), 1);
        let subs = fake.subscriptions("u1");
        assert!(subs.contains(&"SHFE.rb2601".parse().unwrap()));
        assert!(!subs.contains(&"SHFE.rb2605".parse().unwrap()));
        assert_eq!(hub.groups()[0].instruments, 1);

        hub.detach(&account("acc-a"));
        assert_eq!(hub.group_count(), 0, "无人使用时应解散行情组");
        assert_eq!(fake.stopped().len(), 1, "组解散应停掉网关");
    }

    #[test]
    fn 同一账户不能重复接入() {
        let (hub, _fake) = fake_hub(32);
        let _a = hub
            .attach(
                account("acc-a"),
                attach_cfg("u1", false, true, &["SHFE.rb2601"]),
            )
            .unwrap();
        let again = hub.attach(
            account("acc-a"),
            attach_cfg("u1", false, true, &["SHFE.rb2601"]),
        );
        assert!(again.is_err(), "重复接入会让一个会话收到两份行情");
    }

    #[test]
    fn 同组只选一个录制者且退出后转交() {
        let (hub, _fake) = fake_hub(32);
        let a = hub
            .attach(
                account("acc-a"),
                attach_cfg("u1", false, true, &["SHFE.rb2601"]),
            )
            .unwrap();
        let b = hub
            .attach(
                account("acc-b"),
                attach_cfg("u2", false, true, &["SHFE.rb2601"]),
            )
            .unwrap();
        assert!(a.recorder.load(Ordering::Relaxed), "首个具备资格的账户写盘");
        assert!(
            !b.recorder.load(Ordering::Relaxed),
            "同组不能重复写同一根 K 线"
        );

        hub.detach(&account("acc-a"));
        assert!(b.recorder.load(Ordering::Relaxed), "录制者退出应转交");
    }

    #[test]
    fn 建链失败时回滚且可重新接入() {
        let (hub, fake) = fake_hub(32);
        fake.fail.lock().unwrap().insert("u1".into());
        let failed = hub.attach(
            account("acc-a"),
            attach_cfg("u1", false, true, &["SHFE.rb2601"]),
        );
        assert!(failed.is_err(), "唯一凭据登录失败应直接报错");
        assert_eq!(hub.group_count(), 0, "失败不应留下空组与残留引用");
        assert!(fake.stopped().contains(&"u1".to_string()));

        let ok = hub
            .attach(
                account("acc-b"),
                attach_cfg("u2", false, true, &["SHFE.rb2601"]),
            )
            .expect("换一个可用账户应能重新建组");
        assert_eq!(hub.group_count(), 1);
        assert_eq!(hub.subscribe_count(&["tcp://127.0.0.1:41213".into()]), 1);
        assert_eq!(fake.started(), vec!["u2".to_string()]);
        assert!(ok.recorder.load(Ordering::Relaxed));
    }

    #[test]
    fn 断线后切换备用凭据重连并继续扇出() {
        let (hub, fake) = fake_hub(32);
        let _a = hub
            .attach(
                account("acc-a"),
                attach_cfg("u1", true, true, &["SHFE.rb2601"]),
            )
            .unwrap();
        let b = hub
            .attach(
                account("acc-b"),
                attach_cfg("u2", false, true, &["SHFE.rb2601"]),
            )
            .unwrap();
        assert_eq!(fake.started(), vec!["u1".to_string()]);

        fake.disconnect("u1");
        assert!(
            wait_until(
                || hub
                    .groups()
                    .first()
                    .is_some_and(|g| g.donor == Some(account("acc-b"))),
                Duration::from_secs(3)
            ),
            "断线后应切换凭据重建连接"
        );
        assert_eq!(fake.started(), vec!["u1".to_string(), "u2".to_string()]);
        assert_eq!(hub.groups()[0].restarts, 2, "首建 + 重连各计一次");

        // 新连接上的 tick 仍要扇出到组内所有账户。
        fake.send("u2", tick("SHFE.rb2601"));
        assert!(b.ticks.recv_timeout(Duration::from_secs(2)).is_ok());
    }

    #[test]
    fn 慢消费者只丢自己的行情并计数() {
        let (hub, fake) = fake_hub(1);
        let _a = hub
            .attach(
                account("acc-a"),
                attach_cfg("u1", false, true, &["SHFE.rb2601"]),
            )
            .unwrap();
        for _ in 0..20 {
            fake.send("u1", tick("SHFE.rb2601"));
        }
        assert!(
            wait_until(
                || hub.groups().first().is_some_and(|g| g.dropped > 0),
                Duration::from_secs(3)
            ),
            "队列满应丢弃并计数"
        );
    }
}
