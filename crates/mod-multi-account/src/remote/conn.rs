//! 主控侧与节点之间的一条连接：握手 + 一请求一响应 + 单向推送读取。
//!
//! 交易（[`super::RemoteGateway`]）与行情（[`super::RemoteMdLink`]）共用这套帧收发，
//! 差别只在角色与请求类型。
//!
//! 一条连接自始至终只被一个线程持有：控制连接靠互斥锁串行化，事件与行情数据
//! 连接各有一个专属读线程。TLS 会话不能像明文 socket 那样拆成读写两半，
//! 这条约束正好与现有用法一致。

use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::time::Duration;

use yixin_scope_gateway_ctp::{GatewayError, GatewayResult};
use yixin_scope_tls::Stream;
use yixin_scope_wire::frame::{FrameError, read_frame, write_frame};
use yixin_scope_wire::protocol::{
    CLOCK_SKEW_NOTICE_MS, Hello, Key, MAX_CLOCK_SKEW_MS, PROTOCOL_VERSION, Push, Request, Response,
    Role, Welcome,
};

use super::gateway::NodeEndpoint;

pub(crate) const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
pub(crate) const READ_TIMEOUT: Duration = Duration::from_secs(30);
pub(crate) const WRITE_TIMEOUT: Duration = Duration::from_secs(10);

/// 一条已完成握手的连接。
pub(crate) struct Conn {
    stream: Stream,
}

impl Conn {
    pub(crate) fn open(
        endpoint: &NodeEndpoint,
        role: Role,
        key: &Key,
    ) -> GatewayResult<(Conn, Welcome)> {
        let node_id = endpoint.id.as_str();
        let address = endpoint.address.as_str();
        let addr: SocketAddr = resolve(address)?;
        let tcp = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT)
            .map_err(|e| GatewayError::Node(format!("连接节点 {node_id}（{address}）失败：{e}")))?;
        let mut stream = wrap_tls(endpoint, tcp)?;
        // 报单路径上的连接必须关掉 Nagle，否则小额委托会被延迟合并。
        let _ = stream.set_nodelay(true);
        let _ = stream.set_read_timeout(Some(READ_TIMEOUT));
        let _ = stream.set_write_timeout(Some(WRITE_TIMEOUT));
        write_frame(
            &mut stream,
            &Hello {
                version: PROTOCOL_VERSION,
                role,
                key: key.clone(),
                token: endpoint.token.clone(),
                client: format!("controller/{}", std::process::id()),
                ts_ms: yixin_scope_wire::now_ms(),
            },
        )
        .map_err(wire_err)?;
        let welcome: Welcome = read_frame(&mut stream).map_err(wire_err)?;
        // 节点拒绝握手时回空 node_id：单列一条错误，比让上层读到一个空节点更清楚。
        if welcome.node_id.trim().is_empty() {
            let hint = if welcome.clock_skew_ms.abs() > MAX_CLOCK_SKEW_MS {
                format!("两端时钟相差 {} ms，超出允许范围", welcome.clock_skew_ms)
            } else {
                "协议版本或访问口令不符".to_string()
            };
            return Err(GatewayError::Node(format!(
                "节点 {node_id}（{address}）拒绝了握手：{hint}"
            )));
        }
        if welcome.version != PROTOCOL_VERSION {
            return Err(GatewayError::Node(format!(
                "节点 {node_id} 协议版本 {} 与本机 {PROTOCOL_VERSION} 不一致",
                welcome.version
            )));
        }
        // 节点没带时间戳（老版本）或偏差为 0 时不必多说。
        if welcome.ts_ms != 0 && welcome.clock_skew_ms.abs() > CLOCK_SKEW_NOTICE_MS {
            if welcome.clock_skew_ms.abs() > MAX_CLOCK_SKEW_MS {
                return Err(GatewayError::Node(format!(
                    "节点 {node_id} 与本机时钟相差 {} ms，已超出 {} ms；请先校时",
                    welcome.clock_skew_ms, MAX_CLOCK_SKEW_MS
                )));
            }
            tracing::warn!(
                target = "node",
                node = %node_id,
                skew_ms = welcome.clock_skew_ms,
                "与节点存在时钟偏差，仍在阈值内"
            );
        }
        Ok((Conn { stream }, welcome))
    }

    pub(crate) fn request(&mut self, req: &Request) -> GatewayResult<Response> {
        write_frame(&mut self.stream, req).map_err(wire_err)?;
        read_frame(&mut self.stream).map_err(wire_err)
    }

    pub(crate) fn next_push(&mut self) -> GatewayResult<Push> {
        read_frame(&mut self.stream).map_err(wire_err)
    }
}

/// 按端点配置决定明文还是 mTLS。
///
/// 证书在每次建连时读一次：文件只有几 KB、重连间隔又是秒级，
/// 相比把 `Client` 缓存在端点里换来的一致性，这点开销不值一提。
fn wrap_tls(endpoint: &NodeEndpoint, tcp: TcpStream) -> GatewayResult<Stream> {
    let Some(dir) = endpoint.tls_dir.as_ref() else {
        return Ok(Stream::Plain(tcp));
    };
    let files = yixin_scope_tls::Paths::client(dir);
    files.ensure_present().map_err(|e| {
        GatewayError::Node(format!("节点 {} 的控制通道证书不可用：{e}", endpoint.id))
    })?;
    files
        .client_tls()
        .and_then(|client| client.connect(tcp))
        .map_err(|e| GatewayError::Node(format!("与节点 {} 的 TLS 握手失败：{e}", endpoint.id)))
}

pub(crate) fn resolve(address: &str) -> GatewayResult<SocketAddr> {
    address
        .to_socket_addrs()
        .map_err(|e| GatewayError::Node(format!("节点地址无法解析 {address}：{e}")))?
        .next()
        .ok_or_else(|| GatewayError::Node(format!("节点地址无解析结果：{address}")))
}

pub(crate) fn wire_err(e: FrameError) -> GatewayError {
    GatewayError::Node(match e {
        FrameError::Closed => "节点关闭了连接".to_string(),
        other => other.to_string(),
    })
}

/// 锁中毒时沿用内部数据：网关状态坏了也比整条会话 panic 好。
pub(crate) fn self_lock<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}
