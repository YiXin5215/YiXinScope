//! 账户宿主：在本机持有一个 CTP 交易网关，处理主控下发的控制请求。
//!
//! 节点不懂策略，也不持账本：它只负责「把请求原样交给柜台」和「把回报原样
//! 推回去」。策略、风控、账本仍在主控——这样才有一份权威账本，不会出现
//! 两边各记一套、对不上时不知道该信谁。

use std::collections::VecDeque;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use yixin_core::{Event, OrderId, OrderRequest, SpecSource, TradingCalendar};
use yixin_scope_app::config::{AccountConfig, StaleAction};
use yixin_scope_app::flow_tag;
use yixin_gateway_ctp::{CtpTdConfig, TdGateway};
use yixin_gateway_api::TdGatewayApi;
use yixin_scope_wire::protocol::{Push, Request, Response};

use crate::push::PushSink;

/// 主控失联判定：事件连接归零后等这么久才认为「主控真的没了」。
///
/// 主控重启、网络抖动都会短暂断开事件连接；留一段宽限期，避免每次重连
/// 都把节点推进保护状态、把在途单全撤了。
const LOST_GRACE: Duration = Duration::from_secs(10);

/// 保护状态下重试撤单的间隔。
const GUARD_INTERVAL: Duration = Duration::from_secs(5);

/// 幂等窗口：保留最近这么多条指令的结果。
///
/// 只覆盖「控制连接断了、主控重发同一条指令」的场景；更久的历史由主控账本
/// 和柜台查询兜底，节点不承担长期去重。
const DEDUPE_WINDOW: usize = 256;

/// 断线期间回报缓存的深度上限。
///
/// 主控掉线几分钟内的回报靠它补发；再长就以重连后的快照为准，
/// 无界缓存只会把节点内存吃光。
const EVENT_BACKLOG: usize = 4096;

/// 去重窗口的落盘格式。
#[derive(Default, Serialize, Deserialize)]
struct DedupeFile {
    client: String,
    entries: Vec<(u64, Option<OrderId>)>,
}

/// 主控下发过的指令编号与结果。
struct Dedupe {
    /// 上一条控制连接的客户端标识。主控进程重启后编号会从头开始，
    /// 必须清空窗口，否则新指令会被误判成重复。
    client: String,
    entries: Vec<(u64, Option<OrderId>)>,
    /// 落盘路径：`None` 表示只在内存里（单元测试）。
    ///
    /// 节点重启（升级、机器重启）后主控会重发没收到响应的指令，
    /// 窗口不落盘就会把同一笔委托打进柜台两次。
    path: Option<PathBuf>,
}

impl Dedupe {
    /// 从磁盘恢复窗口；文件缺失按空窗口启动，损坏则告警后丢弃。
    fn load(path: Option<PathBuf>) -> Self {
        let mut dedupe = Dedupe {
            client: String::new(),
            entries: Vec::new(),
            path,
        };
        let Some(file) = dedupe.path.as_ref() else {
            return dedupe;
        };
        let text = match fs::read_to_string(file) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return dedupe,
            Err(e) => {
                tracing::warn!(path = %file.display(), %e, "去重窗口读取失败，按空窗口启动");
                return dedupe;
            }
        };
        match serde_json::from_str::<DedupeFile>(&text) {
            Ok(saved) => {
                dedupe.client = saved.client;
                dedupe.entries = saved.entries;
                // 文件被手工改过也不让窗口无限增长。
                let excess = dedupe.entries.len().saturating_sub(DEDUPE_WINDOW);
                dedupe.entries.drain(..excess);
                tracing::info!(
                    path = %file.display(),
                    client = %dedupe.client,
                    entries = dedupe.entries.len(),
                    "已恢复去重窗口"
                );
            }
            Err(e) => {
                tracing::warn!(path = %file.display(), %e, "去重窗口文件损坏，按空窗口启动");
            }
        }
        dedupe
    }

    fn reset_if_new_client(&mut self, client: &str) {
        if self.client == client {
            return;
        }
        self.client = client.to_string();
        self.entries.clear();
        self.persist();
    }

    fn lookup(&self, cmd: u64) -> Option<Option<OrderId>> {
        self.entries
            .iter()
            .find(|(c, _)| *c == cmd)
            .map(|(_, id)| *id)
    }

    fn remember(&mut self, cmd: u64, id: Option<OrderId>) {
        if self.entries.len() >= DEDUPE_WINDOW {
            self.entries.remove(0);
        }
        self.entries.push((cmd, id));
        self.persist();
    }

    /// 整份窗口写盘：条目最多几百条，写一次是毫秒级，换来重启后的幂等。
    ///
    /// 先写临时文件再改名：掉电时不会留下半截 JSON，否则下次启动虽然能降级
    /// 成空窗口，但也就丢掉了这层保护。
    fn persist(&self) {
        let Some(path) = self.path.as_ref() else {
            return;
        };
        let body = DedupeFile {
            client: self.client.clone(),
            entries: self.entries.clone(),
        };
        let text = match serde_json::to_string(&body) {
            Ok(text) => text,
            Err(e) => {
                tracing::warn!(%e, "去重窗口序列化失败");
                return;
            }
        };
        if let Some(dir) = path.parent() {
            if let Err(e) = fs::create_dir_all(dir) {
                tracing::warn!(dir = %dir.display(), %e, "去重窗口目录创建失败");
                return;
            }
        }
        let tmp = path.with_extension("json.tmp");
        if let Err(e) = fs::write(&tmp, text).and_then(|()| fs::rename(&tmp, path)) {
            tracing::warn!(path = %path.display(), %e, "去重窗口写盘失败");
        }
    }
}

/// 断线期间攒下的回报。
#[derive(Default)]
struct Backlog {
    queue: VecDeque<Push>,
    /// 因队列满被丢掉的条数，补发时统一告警。
    dropped: usize,
}

/// 入缓存：只收「重连后不会重新推一遍」的帧。
///
/// 快照、合约表、心跳、行情在重连时都会重新推，缓存它们只会白吃内存。
fn push_backlog(backlog: &mut Backlog, push: Push) {
    if !matches!(push, Push::Event(_) | Push::Notice { .. }) {
        return;
    }
    if backlog.queue.len() >= EVENT_BACKLOG {
        backlog.queue.pop_front();
        backlog.dropped += 1;
    }
    backlog.queue.push_back(push);
}

/// 主控在线情况。
#[derive(Default)]
struct Liveness {
    /// 当前事件连接数。
    events: usize,
    /// 事件连接归零的时刻。
    since: Option<Instant>,
    /// 上次执行保护动作的时刻。
    last_guard: Option<Instant>,
}

/// 一个由本节点托管的账户。
pub(crate) struct AccountHost {
    name: String,
    /// 账户配置副本：行情链路要用它取本机前置与凭据，主控只能给资金账号。
    config: AccountConfig,
    gateway: Arc<TdGateway>,
    pushes: Mutex<Vec<PushSink>>,
    /// 没有事件连接时先攒下来的回报，主控重连后补发。
    backlog: Mutex<Backlog>,
    /// 上一次事件连接的主控进程标识，用来判断重连的是不是同一个主控。
    events_client: Mutex<String>,
    liveness: Mutex<Liveness>,
    dedupe: Mutex<Dedupe>,
    action: StaleAction,
}

impl AccountHost {
    /// 建网关并起回报泵。密码缺失直接报错：带着空口令启动只会在登录阶段
    /// 反复失败，不如在启动时就告诉运维缺哪一项。
    pub(crate) fn new(
        cfg: &AccountConfig,
        specs: Arc<dyn SpecSource>,
        calendar: TradingCalendar,
        order_ref_file: PathBuf,
        dedupe_file: PathBuf,
        flow_dir: PathBuf,
        action: StaleAction,
    ) -> anyhow::Result<Arc<Self>> {
        let password = cfg.effective_password();
        if password.trim().is_empty() {
            anyhow::bail!(
                "账户「{}」未提供密码：请设置环境变量 {} 或在账户配置里填写 password",
                cfg.name,
                cfg.password_env
                    .as_deref()
                    .filter(|k| !k.trim().is_empty())
                    .unwrap_or("YIXIN_CTP_PASSWORD")
            );
        }
        let td_config = CtpTdConfig {
            front_addrs: cfg.td_front_addrs(),
            broker_id: cfg.broker_id.clone(),
            user_id: cfg.user_id.clone(),
            password,
            app_id: cfg.app_id.clone(),
            auth_code: cfg.effective_auth_code(),
            product_info: cfg.effective_product_info(),
            investor_id: cfg.investor_id.clone(),
            flow_path: flow_dir
                .join("td")
                .join(flow_tag(&cfg.name))
                .to_string_lossy()
                .into_owned(),
            production_mode: cfg.production_mode,
            order_ref_file,
        };
        tracing::info!(
            account = %cfg.name,
            credential = %cfg.credential_hint(),
            "节点已加载账户凭据"
        );
        let (gateway, events) = TdGateway::new(td_config, specs, calendar);
        let host = Arc::new(AccountHost {
            name: cfg.name.clone(),
            config: cfg.clone(),
            gateway: Arc::new(gateway),
            pushes: Mutex::new(Vec::new()),
            backlog: Mutex::new(Backlog::default()),
            events_client: Mutex::new(String::new()),
            liveness: Mutex::new(Liveness::default()),
            dedupe: Mutex::new(Dedupe::load(Some(dedupe_file))),
            action,
        });
        host.spawn_event_pump(events);
        Ok(host)
    }

    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    /// 资金账号：主控建行情链路时只知道这个，凭据由本机配置补齐。
    pub(crate) fn user_id(&self) -> &str {
        &self.config.user_id
    }

    /// 账户配置副本，供行情链路取前置与口令。
    pub(crate) fn account_config(&self) -> &AccountConfig {
        &self.config
    }

    /// 是否已发起启动。主控据此判断重连后要不要补发 `Start`。
    pub(crate) fn is_started(&self) -> bool {
        self.gateway.is_started()
    }

    /// 挂一条事件连接，并把当前快照立刻推过去，主控不必等下一轮轮询。
    ///
    /// `client` 是主控进程标识：同一个主控进程断线重连时补发断线期间的回报，
    /// 换了进程（主控重启）就丢弃缓存——新会话的账本还没建起来，把上一个会话
    /// 的回报灌进去只会制造幽灵委托，快照本来就够它对齐柜台。
    pub(crate) fn attach_events(&self, sink: PushSink, client: &str) {
        {
            let mut live = self.lock_liveness();
            live.events += 1;
            live.since = None;
        }
        let same_master = {
            let mut last = self.lock_events_client();
            let same = !last.is_empty() && last.as_str() == client;
            *last = client.to_string();
            same
        };
        let id = sink.id();
        let mut list = self.lock_pushes();
        list.push(sink);
        drop(list);
        // 断线期间攒下的回报先补发：它们比下面的快照旧，先旧后新，
        // 主控最后看到的仍是最新状态，不会被过期回报覆盖回退。
        if same_master {
            self.replay_backlog();
        } else {
            self.drop_backlog();
        }
        self.broadcast(Push::Snapshot(Box::new(self.gateway.snapshot())));
        tracing::info!(account = %self.name, sink = id, "主控事件连接已接入");

        // 主控回来就立刻把行情清单补上，避免界面在重启后一段时间显示空合约表。
        let instruments = self.gateway.instruments();
        if !instruments.is_empty() {
            self.broadcast(Push::Instruments(Box::new(instruments)));
        }
    }

    /// 事件连接退出：列表中剔除并更新在线状态。
    pub(crate) fn detach_events(&self, id: u64) {
        self.lock_pushes().retain(|s| s.id() != id);
        let mut live = self.lock_liveness();
        live.events = live.events.saturating_sub(1);
        if live.events == 0 {
            live.since = Some(Instant::now());
            tracing::warn!(account = %self.name, "主控事件连接全部断开，进入失联宽限");
        }
    }

    /// 处理一条控制请求。
    ///
    /// `client` 是主控在握手时报的标识：同一个主控进程重连时保持去重窗口，
    /// 换了进程则清空，否则主控重启后的第一条指令会被判成重复而不执行。
    pub(crate) fn handle(&self, req: Request, client: &str) -> Response {
        match req {
            Request::Ping => Response::Ok,
            Request::Start => {
                if self.gateway.is_started() {
                    return Response::Ok;
                }
                match self.gateway.start() {
                    Ok(()) => {
                        tracing::info!(account = %self.name, "账户网关已启动");
                        self.broadcast(Push::Notice {
                            level: "info".into(),
                            message: format!("账户 {} 网关已启动", self.name),
                        });
                        Response::Ok
                    }
                    Err(e) => Response::Err {
                        message: e.to_string(),
                    },
                }
            }
            Request::Stop => {
                self.gateway.stop();
                tracing::info!(account = %self.name, "账户网关已停止");
                Response::Ok
            }
            Request::Refresh => match self.gateway.refresh() {
                Ok(()) => Response::Ok,
                Err(e) => Response::Err {
                    message: e.to_string(),
                },
            },
            Request::Snapshot => Response::Snapshot(Box::new(self.gateway.snapshot())),
            Request::Instruments => Response::Instruments(Box::new(self.gateway.instruments())),
            Request::Place { cmd, order } => self.place(cmd, order, client),
            Request::Cancel { cmd, id } => self.cancel(cmd, id, client),
            // 行情请求走行情连接；混进控制连接说明主控侧接线错了。
            other => Response::Err {
                message: format!("控制连接不接受该请求：{other:?}"),
            },
        }
    }

    fn place(&self, cmd: u64, order: OrderRequest, client: &str) -> Response {
        let mut dedupe = self.lock_dedupe();
        dedupe.reset_if_new_client(client);
        if let Some(previous) = dedupe.lookup(cmd) {
            return match previous {
                Some(order_id) => Response::Ack {
                    order_id,
                    duplicate: true,
                },
                // 上一次同号指令被柜台拒绝：原样回同一条错误，避免主控重试出新单。
                None => Response::Err {
                    message: "该指令此前已被拒绝".into(),
                },
            };
        }
        if self.is_lost() && !order.offset.is_close() {
            let message = format!(
                "主控失联超过 {} 秒，节点拒绝开仓（平仓不受限）",
                LOST_GRACE.as_secs()
            );
            tracing::error!(account = %self.name, %message);
            return Response::Err { message };
        }
        match self.gateway.place_order(order) {
            Ok(order_id) => {
                dedupe.remember(cmd, Some(order_id));
                Response::Ack {
                    order_id,
                    duplicate: false,
                }
            }
            Err(e) => {
                dedupe.remember(cmd, None);
                Response::Err {
                    message: e.to_string(),
                }
            }
        }
    }

    fn cancel(&self, cmd: u64, id: OrderId, client: &str) -> Response {
        let mut dedupe = self.lock_dedupe();
        dedupe.reset_if_new_client(client);
        if dedupe.lookup(cmd).is_some() {
            // 撤单天然幂等：重发同一条只回 Ok，不必区分是否重复。
            return Response::Ok;
        }
        match self.gateway.cancel_order(id) {
            Ok(()) => {
                dedupe.remember(cmd, None);
                Response::Ok
            }
            Err(e) => Response::Err {
                message: e.to_string(),
            },
        }
    }

    /// 周期性工作：推送快照与心跳、执行失联保护。
    pub(crate) fn tick(&self, snapshot_due: bool, heartbeat_due: bool) {
        let connected = self.lock_liveness().events > 0;
        if self.action != StaleAction::Halt && self.is_lost() {
            self.guard();
        }
        if !connected {
            return;
        }
        if snapshot_due {
            self.broadcast(Push::Snapshot(Box::new(self.gateway.snapshot())));
        }
        if heartbeat_due {
            self.broadcast(Push::Heartbeat {
                ts_ms: chrono::Utc::now().timestamp_millis(),
            });
        }
    }

    /// 失联保护：撤掉在途单；配置为 `halt` 时连网关一起停掉。
    ///
    /// 默认只撤单不开新仓——自动平仓会在主控不知情时把仓位打掉，
    /// 那才是真正的风险失控。
    fn guard(&self) {
        {
            let mut live = self.lock_liveness();
            if live
                .last_guard
                .is_some_and(|t| t.elapsed() < GUARD_INTERVAL)
            {
                return;
            }
            live.last_guard = Some(Instant::now());
        }
        let snapshot = self.gateway.snapshot();
        let active: Vec<OrderId> = snapshot
            .orders
            .iter()
            .filter(|o| o.status.is_active())
            .map(|o| o.id)
            .collect();
        if active.is_empty() {
            return;
        }
        let mut cancelled = 0usize;
        for id in active {
            match self.gateway.cancel_order(id) {
                Ok(()) => cancelled += 1,
                Err(e) => tracing::warn!(account = %self.name, order = id, %e, "失联保护撤单失败"),
            }
        }
        tracing::warn!(
            account = %self.name,
            cancelled,
            action = ?self.action,
            "主控失联保护已撤在途单"
        );
        if self.action == StaleAction::Halt {
            self.gateway.stop();
            tracing::error!(account = %self.name, "主控失联且配置为 halt，已停止账户网关");
        }
    }

    fn is_lost(&self) -> bool {
        let live = self.lock_liveness();
        live.events == 0 && live.since.is_some_and(|t| t.elapsed() >= LOST_GRACE)
    }

    fn broadcast(&self, push: Push) {
        let mut list = self.lock_pushes();
        if list.is_empty() {
            drop(list);
            // 没有主控在看：回报先攒着，重连时补发。发送成功但写失败
            // （主控突然断线）由 `retain` 剔掉，下一帧就会落进缓存。
            push_backlog(&mut self.lock_backlog(), push);
            return;
        }
        list.retain(|sink| sink.send(push.clone()));
    }

    /// 补发断线期间攒下的回报，返回补发条数。
    fn replay_backlog(&self) {
        let (queued, dropped) = {
            let mut backlog = self.lock_backlog();
            let queued: Vec<Push> = backlog.queue.drain(..).collect();
            let dropped = std::mem::replace(&mut backlog.dropped, 0);
            (queued, dropped)
        };
        if queued.is_empty() && dropped == 0 {
            return;
        }
        let count = queued.len();
        for push in queued {
            self.broadcast(push);
        }
        if dropped > 0 {
            tracing::warn!(
                account = %self.name,
                count,
                dropped,
                "断线期间回报超过缓存上限，最旧的部分已丢弃，以重连快照为准"
            );
        } else {
            tracing::info!(account = %self.name, count, "已补发断线期间的回报");
        }
    }

    fn spawn_event_pump(self: &Arc<Self>, events: crossbeam_channel::Receiver<Event>) {
        let host = Arc::clone(self);
        let spawned = thread::Builder::new()
            .name(format!("node-td-{}", host.name))
            .spawn(move || {
                while let Ok(event) = events.recv() {
                    host.broadcast(Push::Event(Box::new(event)));
                }
                tracing::warn!(account = %host.name, "回报通道已关闭");
            });
        if let Err(e) = spawned {
            tracing::error!(account = %self.name, %e, "回报泵线程创建失败");
        }
    }

    /// 主控换进程后直接丢弃断线缓存。
    fn drop_backlog(&self) {
        let mut backlog = self.lock_backlog();
        let count = backlog.queue.len();
        if count > 0 {
            tracing::info!(account = %self.name, count, "主控换进程，丢弃上一会话的回报缓存");
        }
        backlog.queue.clear();
        backlog.dropped = 0;
    }

    fn lock_pushes(&self) -> std::sync::MutexGuard<'_, Vec<PushSink>> {
        self.pushes.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn lock_backlog(&self) -> std::sync::MutexGuard<'_, Backlog> {
        self.backlog.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn lock_events_client(&self) -> std::sync::MutexGuard<'_, String> {
        self.events_client.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn lock_liveness(&self) -> std::sync::MutexGuard<'_, Liveness> {
        self.liveness.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn lock_dedupe(&self) -> std::sync::MutexGuard<'_, Dedupe> {
        self.dedupe.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "yixin-scope-node-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn 去重窗口按指令号命中历史结果() {
        let mut d = Dedupe::load(None);
        d.reset_if_new_client("master-a");
        assert_eq!(d.lookup(1), None);
        d.remember(1, Some(42));
        assert_eq!(d.lookup(1), Some(Some(42)));
        // 被拒绝的指令也要留痕：否则主控重试会打出第二笔。
        d.remember(2, None);
        assert_eq!(d.lookup(2), Some(None));
    }

    #[test]
    fn 主控换进程后清空去重窗口() {
        let mut d = Dedupe::load(None);
        d.reset_if_new_client("master-a");
        d.remember(7, Some(9));
        // 同一进程重连：窗口必须保留，指令号是持续的。
        d.reset_if_new_client("master-a");
        assert_eq!(d.lookup(7), Some(Some(9)));
        // 主控重启后指令号从 1 重来，旧窗口不清空会误判成重复。
        d.reset_if_new_client("master-b");
        assert_eq!(d.lookup(7), None);
    }

    #[test]
    fn 去重窗口有上限() {
        let mut d = Dedupe::load(None);
        d.reset_if_new_client("master-a");
        for cmd in 0..(DEDUPE_WINDOW as u64 + 10) {
            d.remember(cmd, Some(cmd));
        }
        assert_eq!(d.entries.len(), DEDUPE_WINDOW);
        // 最早的一批已被淘汰，最近的仍在。
        assert_eq!(d.lookup(0), None);
        assert!(d.lookup(DEDUPE_WINDOW as u64 + 9).is_some());
    }

    #[test]
    fn 节点重启后去重窗口仍然命中() {
        let dir = temp_dir("dedupe");
        let file = dir.join("sim.json");
        {
            let mut d = Dedupe::load(Some(file.clone()));
            d.reset_if_new_client("controller/1234");
            d.remember(11, Some(1001));
            d.remember(12, None);
        }
        // 模拟节点重启：进程内状态全丢，只剩磁盘。
        let d = Dedupe::load(Some(file));
        assert_eq!(d.client, "controller/1234");
        // 主控没重启，重发 11 必须拿到原来的柜台委托号，而不是再打一笔。
        assert_eq!(d.lookup(11), Some(Some(1001)));
        assert_eq!(d.lookup(12), Some(None));
        assert_eq!(d.lookup(13), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn 去重窗口文件损坏时按空窗口启动() {
        let dir = temp_dir("dedupe-broken");
        let file = dir.join("sim.json");
        fs::create_dir_all(&dir).unwrap();
        fs::write(&file, "{ 半截").unwrap();
        let d = Dedupe::load(Some(file));
        assert_eq!(d.client, "");
        assert!(d.entries.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn 回报缓存只收重连后不会重推的帧() {
        let mut backlog = Backlog::default();
        push_backlog(&mut backlog, Push::Heartbeat { ts_ms: 1 });
        push_backlog(
            &mut backlog,
            Push::Snapshot(Box::new(yixin_gateway_ctp::TdSnapshot::empty())),
        );
        assert!(backlog.queue.is_empty());
        push_backlog(
            &mut backlog,
            Push::Notice {
                level: "warn".into(),
                message: "测试".into(),
            },
        );
        assert_eq!(backlog.queue.len(), 1);
    }

    #[test]
    fn 回报缓存有上限并累计丢弃数() {
        let mut backlog = Backlog::default();
        for i in 0..(EVENT_BACKLOG + 3) {
            push_backlog(
                &mut backlog,
                Push::Notice {
                    level: "info".into(),
                    message: i.to_string(),
                },
            );
        }
        assert_eq!(backlog.queue.len(), EVENT_BACKLOG);
        assert_eq!(backlog.dropped, 3);
    }
}
