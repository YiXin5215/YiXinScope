//! 远程行情链路：控制连接发订阅，数据连接收 tick。
//!
//! 与交易连接一样拆成两条 TCP：订阅指令不能被 tick 队列堵住，tick 也不能被
//! 一次慢订阅顶住。节点按 `Key::Md(id)` 把两条连接认成同一条链路。
//!
//! 这里不做断线重连——tick 连接一断，本结构的发送端随之销毁，共享行情枢纽
//! 会当作一次「凭据失效」，按成员顺序重建链路（新链路拿新的 id）。枢纽已经
//! 有重连逻辑，这里再叠一层只会让同一组仓位收到两份行情。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use crossbeam_channel::{Sender, bounded};
use yixin_core::{InstrumentId, SpecSource, Tick, TradingCalendar};
use yixin_scope_gateway_ctp::CtpMdConfig;
use yixin_scope_wire::protocol::{Key, MdOpen, Push, Request, Response, Role};

use super::conn::{Conn, self_lock};
use super::gateway::{NodeEndpoint, NodeRegistry};
use crate::md_hub::{MdFactory, MdLink, default_md_factory};

/// 主控侧 tick 缓冲：与本地行情网关同量级，够撑住几秒的突发。
const TICK_CAPACITY: usize = 8_192;

/// 按账户归属造行情链路：`None` 走本机 CTP，`Some(id)` 走远程节点。
pub fn node_md_factory(
    specs: Arc<dyn SpecSource>,
    calendar: TradingCalendar,
    nodes: Arc<NodeRegistry>,
) -> MdFactory {
    let local = default_md_factory(specs, calendar);
    Arc::new(move |cfg: CtpMdConfig, node: Option<String>| {
        let node_id = node.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let Some(node_id) = node_id else {
            return local(cfg, None);
        };
        let Some(endpoint) = nodes.get(node_id) else {
            // 配置校验会拦住这种引用；走到这里说明配置被绕过，宁可显式失败。
            let reason = format!("账户所属节点 {node_id} 未配置，无法建立行情链路");
            tracing::error!(%reason, "远程行情不可用");
            let (_tx, rx) = bounded(1);
            return (Box::new(DeadMdLink { reason }) as Box<dyn MdLink>, rx);
        };
        let open = MdOpen {
            user_id: cfg.user_id.clone(),
            instruments: cfg.instruments.clone(),
            // 流目录由节点在本机决定，主控不必知道对方的磁盘布局。
            flow_path: String::new(),
            drop_stale_ticks: cfg.drop_stale_ticks,
        };
        let (tx, rx) = bounded(TICK_CAPACITY);
        let link = RemoteMdLink {
            endpoint,
            md_id: nodes.next_md_id(),
            open,
            tx: Mutex::new(Some(tx)),
            ctrl: Mutex::new(None),
            pump: Mutex::new(None),
            stop: Arc::new(AtomicBool::new(false)),
            started: AtomicBool::new(false),
        };
        (Box::new(link) as Box<dyn MdLink>, rx)
    })
}

/// 节点缺失时的占位链路：启动即报错，让会话明确失败而不是静默收不到行情。
struct DeadMdLink {
    reason: String,
}

impl MdLink for DeadMdLink {
    fn start(&self) -> Result<(), String> {
        Err(self.reason.clone())
    }

    fn subscribe(&self, _instruments: &[InstrumentId]) -> Result<(), String> {
        Err(self.reason.clone())
    }

    fn unsubscribe(&self, _instruments: &[InstrumentId]) -> Result<(), String> {
        Ok(())
    }

    fn stop(&self) {}
}

/// 远程行情链路。
struct RemoteMdLink {
    endpoint: NodeEndpoint,
    /// 主控分配的链路编号，节点据此把两条连接配对。
    md_id: u64,
    open: MdOpen,
    /// tick 发送端；启动后交给泵线程独占，连接断开时随之销毁。
    tx: Mutex<Option<Sender<Tick>>>,
    ctrl: Mutex<Option<Conn>>,
    pump: Mutex<Option<JoinHandle<()>>>,
    stop: Arc<AtomicBool>,
    started: AtomicBool,
}

impl RemoteMdLink {
    /// 控制请求：链路未启动或连接已断时直接报错，不在这里重连。
    fn call(&self, req: &Request) -> Result<(), String> {
        let mut guard = self_lock(&self.ctrl);
        let Some(conn) = guard.as_mut() else {
            return Err("远程行情链路已断开".to_string());
        };
        match conn.request(req) {
            Ok(Response::Ok) => Ok(()),
            Ok(Response::Err { message }) => Err(message),
            Ok(_) => Err("节点返回了非预期响应".to_string()),
            Err(e) => {
                // 链路坏了就作废，让枢纽按凭据轮换重建，而不是半死状态继续订阅。
                *guard = None;
                Err(e.to_string())
            }
        }
    }

    fn open_conn(&self, role: Role) -> Result<Conn, String> {
        Conn::open(&self.endpoint, role, &Key::Md(self.md_id))
            .map(|(conn, _)| conn)
            .map_err(|e| e.to_string())
    }
}

impl MdLink for RemoteMdLink {
    fn start(&self) -> Result<(), String> {
        if self.started.swap(true, Ordering::SeqCst) {
            return Err("远程行情链路已经启动".to_string());
        }
        // 先建数据连接再发 MdOpen：节点启动链路后会立刻推 tick，
        // 数据连接迟到的那几毫秒正好是开盘最活跃的一段。
        let ticks_conn = match self.open_conn(Role::MdTicks) {
            Ok(conn) => conn,
            Err(e) => {
                self.started.store(false, Ordering::SeqCst);
                return Err(format!("连接节点 {} 的行情通道失败：{e}", self.endpoint.id));
            }
        };
        let mut ctrl = match self.open_conn(Role::MdControl) {
            Ok(conn) => conn,
            Err(e) => {
                self.started.store(false, Ordering::SeqCst);
                return Err(format!(
                    "连接节点 {} 的行情控制通道失败：{e}",
                    self.endpoint.id
                ));
            }
        };
        match ctrl.request(&Request::MdOpen {
            cfg: self.open.clone(),
        }) {
            Ok(Response::Ok) => {}
            Ok(Response::Err { message }) => {
                self.started.store(false, Ordering::SeqCst);
                return Err(format!("节点 {} 拒绝启动行情：{message}", self.endpoint.id));
            }
            Ok(_) => {
                self.started.store(false, Ordering::SeqCst);
                return Err("节点返回了非预期的行情启动响应".to_string());
            }
            Err(e) => {
                self.started.store(false, Ordering::SeqCst);
                return Err(format!("节点 {} 行情启动失败：{e}", self.endpoint.id));
            }
        }
        *self_lock(&self.ctrl) = Some(ctrl);
        let Some(tx) = self_lock(&self.tx).take() else {
            self.started.store(false, Ordering::SeqCst);
            return Err("远程行情链路重复启动".to_string());
        };
        let pump = spawn_ticks(
            ticks_conn,
            tx,
            Arc::clone(&self.stop),
            self.endpoint.id.clone(),
            self.md_id,
        );
        *self_lock(&self.pump) = Some(pump);
        Ok(())
    }

    fn subscribe(&self, instruments: &[InstrumentId]) -> Result<(), String> {
        self.call(&Request::MdSubscribe {
            instruments: instruments.to_vec(),
        })
    }

    fn unsubscribe(&self, instruments: &[InstrumentId]) -> Result<(), String> {
        self.call(&Request::MdUnsubscribe {
            instruments: instruments.to_vec(),
        })
    }

    fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        // 直接断开控制连接：节点读到 EOF 会关掉整条行情链路与数据连接。
        // 发 MdClose 再等响应会把退出路径挂在网络超时上。
        let _ = self_lock(&self.ctrl).take();
        // 不 join：数据线程随连接关闭在毫秒级退出。
        let _ = self_lock(&self.pump).take();
        self.started.store(false, Ordering::SeqCst);
    }
}

impl Drop for RemoteMdLink {
    fn drop(&mut self) {
        self.stop();
    }
}

/// 数据连接读取线程：把节点推送的 tick 转进主控的有界队列。
fn spawn_ticks(
    mut conn: Conn,
    tx: Sender<Tick>,
    stop: Arc<AtomicBool>,
    node_id: String,
    md_id: u64,
) -> JoinHandle<()> {
    thread::Builder::new()
        .name(format!("node-md-{md_id}"))
        .spawn(move || {
            loop {
                if stop.load(Ordering::SeqCst) {
                    return;
                }
                match conn.next_push() {
                    Ok(Push::Tick(tick)) => {
                        // 消费端已销毁（会话退出）时立刻收手，不做无谓读取。
                        if tx.send(*tick).is_err() {
                            return;
                        }
                    }
                    Ok(Push::Heartbeat { .. }) => {}
                    Ok(Push::Notice { level, message }) => {
                        tracing::warn!(
                            target = "node",
                            %node_id,
                            md_id,
                            %level,
                            %message,
                            "节点行情提示"
                        );
                    }
                    // 行情连接上不该出现别的推送；忽略即可，不影响 tick。
                    Ok(_) => {}
                    Err(e) => {
                        if !stop.load(Ordering::SeqCst) {
                            tracing::warn!(
                                target = "node",
                                %node_id,
                                md_id,
                                %e,
                                "远程行情连接中断"
                            );
                        }
                        return;
                    }
                }
            }
        })
        .expect("行情接收线程创建失败")
}
