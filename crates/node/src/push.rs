//! 单向推送写循环：一条连接一个写循环，业务侧只管往队列里塞。
//!
//! 拆出写循环是为了让「推送」与「请求响应」互不阻塞：节点处理下单时
//! 照样能把上一笔的回报推出去，主控也不会因为推送慢而卡住报单。
//!
//! 明文时代读写各占一个线程；换成 TLS 后一条会话不能拆成两半，所以推送
//! 连接只跑写循环，连接是否还活着靠写失败和底层 socket 的非阻塞探测判断。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, TrySendError, bounded, unbounded};
use yixin_scope_tls::Stream;
use yixin_scope_wire::frame::write_frame;
use yixin_scope_wire::protocol::Push;

static NEXT_SINK: AtomicU64 = AtomicU64::new(1);

/// 写循环的空转间隔：队列空时这么久醒一次，顺便探一下连接是否已断。
///
/// 与快照（1s）、心跳（5s）同量级，主控那边看到断线最多晚 1 秒，
/// 远小于节点的失联宽限期。
const POLL_INTERVAL: Duration = Duration::from_secs(1);

/// 推进入口。`send` 返回 false 表示连接已断，调用方应把它从列表里剔掉。
pub(crate) struct PushSink {
    id: u64,
    tx: Sender<Push>,
    /// 写循环是否还活着：行情泵靠它判断数据连接是否已经断了。
    alive: Arc<AtomicBool>,
}

impl PushSink {
    /// 事件推送：一条回报丢了，主控账本就会和柜台对不上，所以不设上限。
    pub(crate) fn events() -> (PushSink, Receiver<Push>) {
        Self::new(unbounded(), "events")
    }

    /// 行情推送：有界，满了丢最新一条。行情是连续流，丢一条不会让策略永久失步，
    /// 但无界队列会把节点内存吃光。
    pub(crate) fn ticks(capacity: usize) -> (PushSink, Receiver<Push>) {
        Self::new(bounded(capacity.max(1)), "ticks")
    }

    fn new(queue: (Sender<Push>, Receiver<Push>), label: &str) -> (PushSink, Receiver<Push>) {
        let (tx, rx) = queue;
        let id = NEXT_SINK.fetch_add(1, Ordering::SeqCst);
        tracing::debug!(label, sink = id, "推送出口已建立");
        (
            PushSink {
                id,
                tx,
                alive: Arc::new(AtomicBool::new(true)),
            },
            rx,
        )
    }

    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    /// 写循环退出时用它把连接标记为不可用。
    pub(crate) fn liveness(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.alive)
    }

    pub(crate) fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Relaxed)
    }

    /// 尽力投递；连接写了错就返回 false。
    pub(crate) fn send(&self, push: Push) -> bool {
        self.tx.send(push).is_ok()
    }

    /// 行情投递：队列满即丢，返回是否入队。
    pub(crate) fn try_send(&self, push: Push) -> bool {
        match self.tx.try_send(push) {
            Ok(()) => true,
            Err(TrySendError::Full(_)) => false,
            Err(TrySendError::Disconnected(_)) => false,
        }
    }
}

/// 推送写循环：在连接线程里跑，直到写失败、对端关闭或发送端全部退出。
///
/// 参数 `alive` 是 [`PushSink::liveness`] 给出的标记，退出前置为 false，
/// 让还持有 sink 的业务侧知道这条连接已经不能用了。
pub(crate) fn write_loop(
    mut stream: Stream,
    rx: Receiver<Push>,
    alive: Arc<AtomicBool>,
    label: &str,
) {
    // 这条连接不收入站帧，读超时只用于 `peer_closed` 的非阻塞探测。
    let _ = stream.set_read_timeout(Some(Duration::from_millis(1)));
    loop {
        match rx.recv_timeout(POLL_INTERVAL) {
            Ok(push) => {
                if write_frame(&mut stream, &push).is_err() {
                    break;
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            // 发送端全没了：没人会再推东西，收尾退出。
            Err(RecvTimeoutError::Disconnected) => break,
        }
        if stream.peer_closed() {
            break;
        }
    }
    alive.store(false, Ordering::Relaxed);
    // 写失败说明对端已不可用；顺手把 TLS 会话关干净。
    let _ = stream.shutdown();
    tracing::debug!(label, "推送写循环已退出");
}
