//! 节点接入服务：握手、鉴权、按角色分发。
//!
//! 每条 TCP 连接在握手时声明角色，节点据此决定它能做什么：
//! 控制连接只能操作自己绑定的那个账户，行情连接只能动自己那条链路。

use std::collections::HashMap;
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use yixin_core::{SpecSource, TradingCalendar};
use yixin_scope_app::AppPaths;
use yixin_scope_app::config::{AccountConfig, AppConfig, NodeConfig};
use yixin_scope_app::flow_tag;
use yixin_scope_tls::{Paths as TlsPaths, Stream};
use yixin_scope_wire::frame::{read_frame, write_frame};
use yixin_scope_wire::protocol::{
    AccountInfo, CLOCK_SKEW_NOTICE_MS, Hello, Key, MAX_CLOCK_SKEW_MS, PROTOCOL_VERSION, Request,
    Response, Role, Welcome,
};

use crate::account::AccountHost;
use crate::md::MdLink;
use crate::push::{self, PushSink};

/// 握手超时：挡住端口扫描与半开连接，正规主控握手在毫秒级完成。
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

/// 行情 tick 队列深度：满了丢 tick，不阻塞 CTP 回调线程。
const MD_TICK_QUEUE: usize = 64 * 1024;

pub(crate) struct NodeServer {
    node_id: String,
    listen: String,
    token: String,
    /// 控制通道的 mTLS 服务端；`None` 表示明文。
    tls: Option<yixin_scope_tls::Server>,
    accounts: HashMap<String, Arc<AccountHost>>,
    /// 已连上的行情数据连接，按 `md_id` 索引，等行情控制连接来认领。
    md_ticks: Mutex<HashMap<u64, PushSink>>,
    specs: Arc<dyn SpecSource>,
    calendar: TradingCalendar,
    flow_dir: PathBuf,
}

impl NodeServer {
    /// 按配置筛出本节点的账户并建好宿主。
    pub(crate) fn new(
        node: &NodeConfig,
        config: &AppConfig,
        paths: &AppPaths,
        specs: Arc<dyn SpecSource>,
        calendar: TradingCalendar,
    ) -> anyhow::Result<Arc<Self>> {
        if node.listen.trim().is_empty() {
            anyhow::bail!("节点「{}」未配置 listen 地址", node.id);
        }
        if node.token.trim().is_empty() {
            tracing::warn!(
                node = %node.id,
                "节点未配置访问口令：只应在受信内网使用，跨机部署必须设置 token"
            );
        }
        let orders_dir = paths.orders_dir();
        let flow_dir = paths.flow_dir();
        let dedupe_dir = flow_dir.join("dedupe");
        let action = node.disconnected_action();
        // 证书缺失时在启动阶段就报错：跑到一半才发现连不上主控更难查。
        let tls = if node.tls {
            let dir = node.tls_dir(paths);
            let files = TlsPaths::server(&dir);
            files.ensure_present()?;
            Some(files.server_tls()?)
        } else {
            None
        };
        let mut accounts = HashMap::new();
        for account in config.accounts.iter().filter(|a| a.enabled) {
            if account.node.as_deref() != Some(node.id.as_str()) {
                continue;
            }
            let host = build_host(
                account,
                &specs,
                &calendar,
                orders_dir.join("order_ref.json"),
                dedupe_dir.join(format!("{}.json", flow_tag(&account.name))),
                flow_dir.clone(),
                action,
            )?;
            accounts.insert(account.name.clone(), host);
        }
        if accounts.is_empty() {
            tracing::warn!(
                node = %node.id,
                "该节点没有任何账户：检查 accounts[].node 是否指错了 id"
            );
        }
        Ok(Arc::new(NodeServer {
            node_id: node.id.clone(),
            listen: node.listen.clone(),
            token: node.token.clone(),
            tls,
            accounts,
            md_ticks: Mutex::new(HashMap::new()),
            specs,
            calendar,
            flow_dir,
        }))
    }

    /// 启动监听并阻塞在接入循环。
    pub(crate) fn run(self: &Arc<Self>) -> anyhow::Result<()> {
        let listener = TcpListener::bind(&self.listen)
            .map_err(|e| anyhow::anyhow!("节点 {} 无法监听 {}：{e}", self.node_id, self.listen))?;
        tracing::info!(
            node = %self.node_id,
            listen = %self.listen,
            accounts = self.accounts.len(),
            "交易节点已就绪"
        );
        self.spawn_ticker();
        for incoming in listener.incoming() {
            match incoming {
                Ok(stream) => {
                    let server = Arc::clone(self);
                    let spawned = thread::Builder::new()
                        .name("node-conn".into())
                        .spawn(move || server.serve(stream));
                    if let Err(e) = spawned {
                        tracing::error!(%e, "接入线程创建失败");
                    }
                }
                Err(e) => tracing::warn!(%e, "接受连接失败"),
            }
        }
        Ok(())
    }

    fn serve(self: Arc<Self>, conn: TcpStream) {
        let _ = conn.set_nodelay(true);
        let _ = conn.set_read_timeout(Some(HANDSHAKE_TIMEOUT));
        // TLS 握手自带超时；明文直接透传，超时沿用上面设置的读超时。
        let mut stream = match &self.tls {
            Some(server) => match server.accept(conn) {
                Ok(stream) => stream,
                Err(e) => {
                    tracing::warn!(%e, "TLS 握手失败，已拒绝该连接");
                    return;
                }
            },
            None => Stream::Plain(conn),
        };
        // 握手阶段重新限时：TLS 握手结束时清掉了自身的超时。
        let _ = stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT));
        let hello: Hello = match read_frame(&mut stream) {
            Ok(hello) => hello,
            Err(e) => {
                tracing::warn!(%e, "握手失败：读不到合法的 Hello");
                return;
            }
        };
        if hello.version != PROTOCOL_VERSION {
            tracing::warn!(
                version = hello.version,
                "拒绝握手：协议版本不一致（本节点 {PROTOCOL_VERSION}）"
            );
            reject(&mut stream, &self.node_id, 0);
            return;
        }
        if !self.token.is_empty() && hello.token != self.token {
            tracing::warn!(
                client = %hello.client,
                role = ?hello.role,
                "拒绝握手：访问口令不符"
            );
            reject(&mut stream, &self.node_id, 0);
            return;
        }
        let now = yixin_scope_wire::now_ms();
        // `ts_ms == 0` 表示对端没提供时间（老版本主控）：跳过校时，不因此断链。
        let clock_skew_ms = if hello.ts_ms == 0 {
            0
        } else {
            now - hello.ts_ms
        };
        if clock_skew_ms.abs() > MAX_CLOCK_SKEW_MS {
            tracing::warn!(
                client = %hello.client,
                skew_ms = clock_skew_ms,
                "拒绝握手：两端时钟偏差过大，请先校时"
            );
            reject(&mut stream, &self.node_id, clock_skew_ms);
            return;
        }
        let welcome = Welcome {
            node_id: self.node_id.clone(),
            version: PROTOCOL_VERSION,
            accounts: self
                .accounts
                .values()
                .map(|host| AccountInfo {
                    account: host.name().to_string(),
                    started: host.is_started(),
                })
                .collect(),
            ts_ms: now,
            clock_skew_ms,
        };
        if write_frame(&mut stream, &welcome).is_err() {
            return;
        }
        if clock_skew_ms.abs() > CLOCK_SKEW_NOTICE_MS {
            tracing::info!(
                client = %hello.client,
                skew_ms = clock_skew_ms,
                "两端时钟存在偏差，仍在阈值内"
            );
        }
        // 握手期间限时是为了挡住扫描；通过之后正常连接不该有读超时。
        let _ = stream.set_read_timeout(None);
        tracing::info!(
            client = %hello.client,
            role = ?hello.role,
            key = ?hello.key,
            tls = stream.is_tls(),
            "主控已接入"
        );
        match hello.role {
            Role::Control => self.serve_control(stream, hello),
            Role::Events => self.serve_events(stream, hello),
            Role::MdControl => self.serve_md_control(stream, hello),
            Role::MdTicks => self.serve_md_ticks(stream, hello),
        }
    }

    /* ------------------------------ 交易控制 ------------------------------ */

    fn serve_control(self: &Arc<Self>, mut stream: Stream, hello: Hello) {
        let Some(host) = self.account_host(&hello.key) else {
            respond(
                &mut stream,
                &Response::Err {
                    message: format!("本节点不托管该账户：{:?}", hello.key),
                },
            );
            return;
        };
        while let Ok(req) = read_frame::<_, Request>(&mut stream) {
            let response = host.handle(req, &hello.client);
            if write_frame(&mut stream, &response).is_err() {
                break;
            }
        }
        tracing::info!(account = %host.name(), "主控控制连接已断开");
    }

    fn serve_events(self: &Arc<Self>, mut stream: Stream, hello: Hello) {
        let Some(host) = self.account_host(&hello.key) else {
            respond(
                &mut stream,
                &Response::Err {
                    message: format!("本节点不托管该账户：{:?}", hello.key),
                },
            );
            return;
        };
        let (sink, queue) = PushSink::events();
        let id = sink.id();
        let alive = sink.liveness();
        host.attach_events(sink, &hello.client);
        // TLS 会话不能拆成读写两半，写循环就在本连接线程里跑；
        // 主控不发入站帧，断开靠写失败与底层探测发现。
        push::write_loop(stream, queue, alive, "events");
        host.detach_events(id);
        tracing::info!(account = %host.name(), "主控事件连接已断开");
    }

    /* ------------------------------ 行情 ------------------------------ */

    fn serve_md_ticks(self: &Arc<Self>, stream: Stream, hello: Hello) {
        let Key::Md(md_id) = hello.key else {
            return;
        };
        let (sink, queue) = PushSink::ticks(MD_TICK_QUEUE);
        let alive = sink.liveness();
        self.md_ticks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(md_id, sink);
        tracing::info!(md_id, "主控行情数据连接已接入");
        push::write_loop(stream, queue, alive, "ticks");
        self.md_ticks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&md_id);
        tracing::info!(md_id, "主控行情数据连接已断开");
    }

    fn serve_md_control(self: &Arc<Self>, mut stream: Stream, hello: Hello) {
        let Key::Md(md_id) = hello.key else {
            return;
        };
        let mut link: Option<MdLink> = None;
        while let Ok(req) = read_frame::<_, Request>(&mut stream) {
            let response = match req {
                Request::Ping => Response::Ok,
                Request::MdOpen { cfg } => match link {
                    Some(_) => Response::Err {
                        message: "行情链路已经启动".into(),
                    },
                    None => match self.open_md(&cfg, md_id) {
                        Ok(opened) => {
                            link = Some(opened);
                            Response::Ok
                        }
                        Err(message) => Response::Err { message },
                    },
                },
                Request::MdSubscribe { instruments } => match link.as_ref() {
                    Some(link) => to_response(link.subscribe(&instruments)),
                    None => Response::Err {
                        message: "行情链路未启动".into(),
                    },
                },
                Request::MdUnsubscribe { instruments } => match link.as_ref() {
                    Some(link) => to_response(link.unsubscribe(&instruments)),
                    None => Response::Err {
                        message: "行情链路未启动".into(),
                    },
                },
                Request::MdClose => {
                    drop(link.take());
                    respond(&mut stream, &Response::Ok);
                    break;
                }
                other => Response::Err {
                    message: format!("行情控制连接不接受该请求：{other:?}"),
                },
            };
            if write_frame(&mut stream, &response).is_err() {
                break;
            }
        }
        drop(link.take());
        // 清掉数据连接登记：写循环随之退出，主控那边会看到连接关闭。
        self.md_ticks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&md_id);
        tracing::info!(md_id, "主控行情控制连接已断开");
    }

    fn open_md(
        &self,
        cfg: &yixin_scope_wire::protocol::MdOpen,
        md_id: u64,
    ) -> Result<MdLink, String> {
        let account = self
            .accounts
            .values()
            .find(|host| host.user_id() == cfg.user_id)
            .map(|host| host.account_config())
            .ok_or_else(|| format!("本节点没有资金账号为 {} 的账户", cfg.user_id))?;
        let sink = self
            .md_ticks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&md_id)
            .ok_or_else(|| "行情数据连接未就绪".to_string())?;
        MdLink::open(
            cfg,
            account,
            self.flow_dir.clone(),
            Arc::clone(&self.specs),
            self.calendar.clone(),
            sink,
        )
    }

    /* ------------------------------ 周期任务 ------------------------------ */

    /// 每 500ms 一拍：偶数拍推快照（1s），每 10 拍推心跳（5s）。
    fn spawn_ticker(self: &Arc<Self>) {
        let hosts: Vec<Arc<AccountHost>> = self.accounts.values().cloned().collect();
        let spawned = thread::Builder::new()
            .name("node-ticker".into())
            .spawn(move || {
                let mut beat: u64 = 0;
                loop {
                    thread::sleep(Duration::from_millis(500));
                    beat = beat.wrapping_add(1);
                    let snapshot_due = beat % 2 == 0;
                    let heartbeat_due = beat % 10 == 0;
                    for host in &hosts {
                        host.tick(snapshot_due, heartbeat_due);
                    }
                }
            });
        if let Err(e) = spawned {
            tracing::error!(%e, "节拍线程创建失败，主控将收不到周期快照");
        }
    }

    fn account_host(&self, key: &Key) -> Option<Arc<AccountHost>> {
        match key {
            Key::Account(name) => self.accounts.get(name).cloned(),
            Key::Md(_) => None,
        }
    }
}

fn build_host(
    account: &AccountConfig,
    specs: &Arc<dyn SpecSource>,
    calendar: &TradingCalendar,
    order_ref_file: PathBuf,
    dedupe_file: PathBuf,
    flow_dir: PathBuf,
    action: yixin_scope_app::config::StaleAction,
) -> anyhow::Result<Arc<AccountHost>> {
    AccountHost::new(
        account,
        Arc::clone(specs),
        calendar.clone(),
        order_ref_file,
        dedupe_file,
        flow_dir,
        action,
    )
}

fn reject(writer: &mut Stream, node_id: &str, clock_skew_ms: i64) {
    // 空 node_id 是「拒绝」标记：主控看到它就报错，不必再开一条错误通道。
    // 同时带上节点侧时间与偏差，主控可以把「时钟不对」直接写进日志。
    let _ = write_frame(
        writer,
        &Welcome {
            node_id: String::new(),
            version: PROTOCOL_VERSION,
            accounts: Vec::new(),
            ts_ms: yixin_scope_wire::now_ms(),
            clock_skew_ms,
        },
    );
    tracing::warn!(node = node_id, "已拒绝一条握手");
    let _ = writer.shutdown();
}

fn to_response(result: Result<(), String>) -> Response {
    match result {
        Ok(()) => Response::Ok,
        Err(message) => Response::Err { message },
    }
}

fn respond(writer: &mut Stream, response: &Response) {
    let _ = write_frame(writer, response);
}
