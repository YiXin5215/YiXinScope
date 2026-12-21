//! 远程网关客户端：一条控制连接 + 一条事件连接。
//!
//! 两条连接分开是为了让「下单」不被「行情/快照推送」堵住：事件连接上每秒有
//! 几百帧快照与回报，如果和下单复用同一个 socket，一次慢写就会把报单顶后。
//!
//! 事件的读取超时设成 [`READ_TIMEOUT`]，节点每 [`HEARTBEAT_INTERVAL`] 发一次
//! 心跳，所以超时只会出现在真断线上；超时后整条连接重建，不做半帧续读。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender, unbounded};
use yixin_core::{Event, OrderId, OrderRequest, RouterError};
use yixin_gateway_ctp::{GatewayError, GatewayResult, TdInstrument, TdSnapshot};
use yixin_gateway_api::TdGatewayApi;
use yixin_scope_wire::protocol::{Key, Push, Request, Response, Role};

use super::conn::{Conn, self_lock};

/// 事件连接退避：1 秒一轮，共 10 轮；不做指数退避，节点重启通常很快。
const RECONNECT_STEPS: u32 = 10;

/// 一个节点的连接信息。由壳层从 `[[nodes]]` 配置转换而来，本 crate 不依赖配置结构。
#[derive(Debug, Clone)]
pub struct NodeEndpoint {
    pub id: String,
    pub address: String,
    pub token: String,
    /// 控制通道证书目录；`None` 表示明文连接。
    ///
    /// 主控从同一个目录取 `ca.pem`/`client.pem`/`client-key.pem`，
    /// 节点用同一份材料的服务器证书，所以两边指向同一个目录即可。
    pub tls_dir: Option<PathBuf>,
}

impl NodeEndpoint {
    pub fn new(
        id: impl Into<String>,
        address: impl Into<String>,
        token: impl Into<String>,
    ) -> Self {
        NodeEndpoint {
            id: id.into(),
            address: address.into(),
            token: token.into(),
            tls_dir: None,
        }
    }

    /// 打开 mTLS：传入与控制台/节点一致的证书目录。
    pub fn with_tls_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.tls_dir = Some(dir.into());
        self
    }

    pub fn tls_enabled(&self) -> bool {
        self.tls_dir.is_some()
    }
}

/// 节点地址表：配置热更新时整体替换，读取方拿克隆即可。
#[derive(Default)]
pub struct NodeRegistry {
    nodes: RwLock<HashMap<String, NodeEndpoint>>,
    /// 行情链路编号发号器：节点按编号把控制连接与数据连接配成一对。
    md_seq: AtomicU64,
}

impl NodeRegistry {
    pub fn new(nodes: Vec<NodeEndpoint>) -> Arc<Self> {
        let map = nodes
            .into_iter()
            .map(|n| (n.id.clone(), n))
            .collect::<HashMap<_, _>>();
        Arc::new(NodeRegistry {
            nodes: RwLock::new(map),
            md_seq: AtomicU64::new(1),
        })
    }

    /// 取下一个行情链路编号。进程内单调递增即可，节点只要求同一瞬间不撞号。
    pub fn next_md_id(&self) -> u64 {
        self.md_seq.fetch_add(1, Ordering::SeqCst)
    }

    /// 整体替换节点表：配置保存后热生效，不必重启应用。
    ///
    /// 已在跑的行情节点的链路不受影响——它们已经持有自己的连接；只有新接入的
    /// 账户才会用新地址。
    pub fn replace(&self, nodes: Vec<NodeEndpoint>) {
        let map = nodes
            .into_iter()
            .map(|n| (n.id.clone(), n))
            .collect::<HashMap<_, _>>();
        if let Ok(mut guard) = self.nodes.write() {
            *guard = map;
        }
    }

    pub fn get(&self, id: &str) -> Option<NodeEndpoint> {
        self.nodes.read().ok().and_then(|m| m.get(id).cloned())
    }

    pub fn ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self
            .nodes
            .read()
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        ids.sort();
        ids
    }
}

/// 远端账户网关。
pub struct RemoteGateway {
    endpoint: NodeEndpoint,
    account: String,
    /// 控制连接：请求/响应独占，失败时置空等下次重建。
    ctrl: Mutex<Option<Conn>>,
    snapshot: Mutex<TdSnapshot>,
    instruments: Mutex<Vec<TdInstrument>>,
    instruments_ready: AtomicBool,
    started: AtomicBool,
    connected: AtomicBool,
    stopped: AtomicBool,
    cmd: AtomicU64,
}

impl RemoteGateway {
    /// 建立到节点的控制与事件连接。
    ///
    /// 控制连接握手失败直接报错，避免生出一个「看起来在跑但发不出单」的会话。
    pub fn connect(
        endpoint: &NodeEndpoint,
        account: &str,
    ) -> GatewayResult<(Arc<Self>, Receiver<Event>)> {
        let gateway = Arc::new(RemoteGateway {
            endpoint: endpoint.clone(),
            account: account.to_string(),
            ctrl: Mutex::new(None),
            snapshot: Mutex::new(TdSnapshot::empty()),
            instruments: Mutex::new(Vec::new()),
            instruments_ready: AtomicBool::new(false),
            started: AtomicBool::new(false),
            connected: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
            cmd: AtomicU64::new(1),
        });
        let (conn, _welcome) =
            Conn::open(endpoint, Role::Control, &Key::Account(account.to_string()))?;
        *self_lock(&gateway.ctrl) = Some(conn);
        gateway.connected.store(true, Ordering::SeqCst);
        let events = gateway.spawn_events();
        Ok((gateway, events))
    }

    /// 事件线程：断线自动重连，重新握手后继续推送。
    fn spawn_events(self: &Arc<Self>) -> Receiver<Event> {
        let (tx, rx) = unbounded();
        let gateway = self.clone();
        let name = format!("node-events-{}", self.account);
        thread::Builder::new()
            .name(name)
            .spawn(move || {
                let sender: Sender<Event> = tx;
                while !gateway.stopped.load(Ordering::SeqCst) {
                    match Conn::open(
                        &gateway.endpoint,
                        Role::Events,
                        &Key::Account(gateway.account.clone()),
                    ) {
                        Ok((mut conn, _welcome)) => {
                            gateway.connected.store(true, Ordering::SeqCst);
                            if gateway.started.load(Ordering::SeqCst) {
                                // 节点可能重启过，重新声明「这个账户应当处于运行态」。
                                let _ = gateway.call(Request::Start);
                            }
                            loop {
                                if gateway.stopped.load(Ordering::SeqCst) {
                                    return;
                                }
                                match conn.next_push() {
                                    Ok(Push::Event(event)) => {
                                        // 接收端在会话销毁后不应阻断事件线程。
                                        let _ = sender.send(*event);
                                    }
                                    Ok(Push::Snapshot(snapshot)) => {
                                        *self_lock(&gateway.snapshot) = *snapshot;
                                    }
                                    Ok(Push::Instruments(list)) => {
                                        if !list.is_empty() {
                                            gateway.instruments_ready.store(true, Ordering::SeqCst);
                                        }
                                        *self_lock(&gateway.instruments) = *list;
                                    }
                                    Ok(Push::Notice { level, message }) => {
                                        tracing::warn!(
                                            target = "node",
                                            node = %gateway.endpoint.id,
                                            account = %gateway.account,
                                            %level,
                                            %message,
                                            "节点提示"
                                        );
                                    }
                                    Ok(Push::Heartbeat { .. }) | Ok(Push::Tick(_)) => {}
                                    Err(e) => {
                                        tracing::warn!(
                                            target = "node",
                                            node = %gateway.endpoint.id,
                                            account = %gateway.account,
                                            %e,
                                            "事件连接中断，准备重连"
                                        );
                                        break;
                                    }
                                }
                            }
                            gateway.connected.store(false, Ordering::SeqCst);
                        }
                        Err(e) => {
                            gateway.connected.store(false, Ordering::SeqCst);
                            tracing::warn!(
                                target = "node",
                                node = %gateway.endpoint.id,
                                account = %gateway.account,
                                %e,
                                "事件连接建立失败"
                            );
                            let _ = e;
                        }
                    }
                    for _ in 0..RECONNECT_STEPS {
                        if gateway.stopped.load(Ordering::SeqCst) {
                            return;
                        }
                        thread::sleep(Duration::from_millis(100));
                    }
                }
            })
            .expect("事件线程创建失败");
        rx
    }

    /// 发一条控制请求。传输失败时重建连接并重试一次；
    /// 写类请求靠 `cmd` 去重，重试不会产生第二笔委托。
    fn call(&self, req: Request) -> GatewayResult<Response> {
        let mut last: Option<GatewayError> = None;
        for attempt in 0..2u32 {
            let mut guard = self_lock(&self.ctrl);
            if guard.is_none() {
                match Conn::open(
                    &self.endpoint,
                    Role::Control,
                    &Key::Account(self.account.clone()),
                ) {
                    Ok((conn, _)) => {
                        *guard = Some(conn);
                        self.connected.store(true, Ordering::SeqCst);
                    }
                    Err(e) => last = Some(e),
                }
            }
            if let Some(conn) = guard.as_mut() {
                match conn.request(&req) {
                    Ok(response) => return Ok(response),
                    Err(e) => {
                        *guard = None;
                        self.connected.store(false, Ordering::SeqCst);
                        last = Some(e);
                    }
                }
            }
            drop(guard);
            if attempt == 0 {
                thread::sleep(Duration::from_millis(100));
            }
        }
        Err(last.unwrap_or_else(|| GatewayError::Node("控制通道不可用".into())))
    }

    fn next_cmd(&self) -> u64 {
        self.cmd.fetch_add(1, Ordering::SeqCst)
    }

    /// 与节点的控制通道当前是否可用。
    pub fn is_connected(&self) -> bool {
        self.connected.load(Ordering::SeqCst)
    }
}

impl TdGatewayApi for RemoteGateway {
    fn start(&self) -> GatewayResult<()> {
        self.call(Request::Start)?;
        self.started.store(true, Ordering::SeqCst);
        Ok(())
    }

    fn stop(&self) {
        self.started.store(false, Ordering::SeqCst);
        let _ = self.call(Request::Stop);
    }

    fn refresh(&self) -> GatewayResult<()> {
        self.call(Request::Refresh).map(|_| ())
    }

    fn snapshot(&self) -> TdSnapshot {
        self_lock(&self.snapshot).clone()
    }

    fn instruments(&self) -> Vec<TdInstrument> {
        self_lock(&self.instruments).clone()
    }

    fn instruments_ready(&self) -> bool {
        self.instruments_ready.load(Ordering::SeqCst)
    }

    fn is_started(&self) -> bool {
        self.started.load(Ordering::SeqCst)
    }

    fn place_order(&self, req: OrderRequest) -> Result<OrderId, RouterError> {
        let cmd = self.next_cmd();
        match self.call(Request::Place { cmd, order: req }) {
            Ok(Response::Ack { order_id, .. }) => Ok(order_id),
            Ok(Response::Err { message }) => Err(RouterError::Rejected(message)),
            Ok(_) => Err(RouterError::Internal("节点返回了非预期响应".into())),
            Err(GatewayError::Node(message)) => Err(RouterError::SendFailed(message)),
            Err(e) => Err(RouterError::SendFailed(e.to_string())),
        }
    }

    fn cancel_order(&self, id: OrderId) -> Result<(), RouterError> {
        let cmd = self.next_cmd();
        match self.call(Request::Cancel { cmd, id }) {
            Ok(Response::Err { message }) => Err(RouterError::Rejected(message)),
            Ok(_) => Ok(()),
            Err(GatewayError::Node(message)) => Err(RouterError::SendFailed(message)),
            Err(e) => Err(RouterError::SendFailed(e.to_string())),
        }
    }
}

impl Drop for RemoteGateway {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::conn::resolve;

    #[test]
    fn 地址解析失败给出明确错误() {
        let err = resolve("no-such-host.invalid:1").unwrap_err();
        assert!(matches!(err, GatewayError::Node(_)));
    }

    #[test]
    fn 节点表按id取回端点() {
        let registry = NodeRegistry::new(vec![NodeEndpoint::new("node-a", "127.0.0.1:7601", "t")]);
        assert_eq!(
            registry.get("node-a").expect("命中").address,
            "127.0.0.1:7601"
        );
        assert!(registry.get("node-b").is_none());
        assert_eq!(registry.ids(), vec!["node-a".to_string()]);
    }
}
