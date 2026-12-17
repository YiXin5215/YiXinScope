//! 交易会话线程编排：回放驱动、停止等待与槽位清理。
//!
//! 与 UI 框架解耦：快照、错误与停止通知通过 [`SessionEvents`] 回调外发，
//! 命令层只负责把回调接到事件总线，不再自己写线程循环和锁轮询。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, TryLockError};
use std::time::{Duration, Instant};

use yixin_core::{Bar, Tick};
use yixin_scope_engine::LiveSnapshot;

use crate::TradingService;

/// 命令层与后台线程共享的会话槽位。
pub type SessionSlot = Arc<Mutex<Option<TradingService>>>;

/// 会话推进过程中对外通知的三个时机。
pub struct SessionEvents {
    pub on_snapshot: Box<dyn Fn(&LiveSnapshot) + Send>,
    pub on_error: Box<dyn Fn(&str) + Send>,
    pub on_stopped: Box<dyn Fn() + Send>,
}

/// 启动回放线程：`ticks` 非空走 tick 回放，否则逐根喂 bar。
///
/// 两条路径共享同一份停止标志、会话槽位与通知节奏；线程退出时清空槽位，
/// 保证停止指令返回后可以直接重新启动会话。
pub fn spawn_replay(
    slot: SessionSlot,
    stop: Arc<AtomicBool>,
    bars: Vec<Bar>,
    ticks: Vec<Tick>,
    interval_ms: u64,
    events: SessionEvents,
) {
    std::thread::spawn(move || {
        if ticks.is_empty() {
            for bar in bars {
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                let snapshot = {
                    // 锁中毒不退出线程：TradingService 内部同样按中毒恢复处理。
                    let guard = slot.lock().unwrap_or_else(|e| e.into_inner());
                    let Some(service) = guard.as_ref() else {
                        break;
                    };
                    if let Err(e) = service.feed_bar(bar) {
                        (events.on_error)(&e.to_string());
                        break;
                    }
                    service.snapshot()
                };
                (events.on_snapshot)(&snapshot);
                std::thread::sleep(Duration::from_millis(interval_ms));
            }
        } else {
            for tick in ticks {
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                let snapshot = {
                    let guard = slot.lock().unwrap_or_else(|e| e.into_inner());
                    let Some(service) = guard.as_ref() else {
                        break;
                    };
                    if let Err(e) = service.feed_tick(tick) {
                        (events.on_error)(&e.to_string());
                        break;
                    }
                    service.snapshot()
                };
                (events.on_snapshot)(&snapshot);
                std::thread::sleep(Duration::from_millis(interval_ms));
            }
        }
        // 锁中毒也要清槽位：否则停止后再启动会一直返回「会话忙」，只能重启应用。
        let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
        *guard = None;
        (events.on_stopped)();
    });
}

/// 请求停止并等待会话槽位释放。
///
/// 会话为空时什么也不做（避免把停止标志留给下一个会话）。返回 `false`
/// 表示超时后会话仍在收尾；命令层据此提示用户可以稍后重试。
pub fn stop_and_wait(slot: &SessionSlot, stop: &AtomicBool, timeout: Duration) -> bool {
    {
        let guard = slot.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none() {
            return true;
        }
        stop.store(true, Ordering::SeqCst);
    }
    let deadline = Instant::now() + timeout;
    loop {
        // 收尾线程会短暂持锁（最后一次同步 + 停网关），用 try_lock 轮询：
        // 既拿到确定结果，又不会卡在锁上错过超时。
        let cleared = match slot.try_lock() {
            Ok(guard) => guard.is_none(),
            // 持锁线程 panic 导致中毒：槽位内容不可信，按未释放处理。
            Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner().is_none(),
            Err(TryLockError::WouldBlock) => false,
        };
        if cleared {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}
