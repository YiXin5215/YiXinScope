//! 节点侧行情链路：本机登录 CTP 行情，把 tick 推回主控。
//!
//! 一条链路 = 主控的一条 `MdControl` 连接 + 一条 `MdTicks` 连接，靠主控分配的
//! `md_id` 配对。凭据（前置、口令）只在本机使用，主控只知道用哪个资金账号。

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use yixin_scope_app::config::AccountConfig;
use yixin_scope_app::{flow_tag, front_tag};
use yixin_core::{InstrumentId, SpecSource, TradingCalendar};
use yixin_scope_gateway_ctp::{CtpMdConfig, MdGateway};
use yixin_scope_wire::protocol::{MdOpen, Push};

use crate::push::PushSink;

/// 行情泵轮询粒度：只影响退出延迟，不影响投递时延（有 tick 就立刻醒）。
const PUMP_SLICE: Duration = Duration::from_millis(200);

/// 一条已启动的行情链路。
pub(crate) struct MdLink {
    gateway: Arc<MdGateway>,
    stop: Arc<AtomicBool>,
    pump: Mutex<Option<JoinHandle<()>>>,
}

impl MdLink {
    /// 按主控给的参数启动行情：前置与口令都取自本机账户配置。
    pub(crate) fn open(
        cfg: &MdOpen,
        account: &AccountConfig,
        flow_dir: PathBuf,
        specs: Arc<dyn SpecSource>,
        calendar: TradingCalendar,
        sink: PushSink,
    ) -> Result<Self, String> {
        let fronts = account.md_front_addrs();
        if fronts.is_empty() {
            return Err(format!("账户「{}」未配置行情前置", account.name));
        }
        let password = account.effective_password();
        if password.trim().is_empty() {
            return Err(format!("账户「{}」未提供行情密码", account.name));
        }
        if cfg.instruments.is_empty() {
            return Err("行情订阅清单为空".to_string());
        }
        // 主控一般留空，由节点按本机磁盘布局决定；留了路径就按主控说的用，
        // 便于运维把流文件放到大容量盘上。
        let flow_path = if cfg.flow_path.trim().is_empty() {
            flow_dir
                .join(flow_tag(&account.name))
                .join(front_tag(&fronts))
                .to_string_lossy()
                .into_owned()
        } else {
            cfg.flow_path.clone()
        };
        let md_config = CtpMdConfig {
            front_addrs: fronts,
            broker_id: account.broker_id.clone(),
            user_id: account.user_id.clone(),
            password,
            flow_path,
            production_mode: account.production_mode,
            instruments: cfg.instruments.clone(),
            drop_stale_ticks: cfg.drop_stale_ticks,
        };
        let (gateway, ticks) = MdGateway::new(md_config, specs, calendar);
        let gateway = Arc::new(gateway);
        gateway.start().map_err(|e| e.to_string())?;
        if let Err(e) = gateway.subscribe(&cfg.instruments) {
            gateway.stop();
            return Err(e.to_string());
        }
        let stop = Arc::new(AtomicBool::new(false));
        let pump = spawn_pump(Arc::clone(&gateway), ticks, sink, Arc::clone(&stop))?;
        tracing::info!(account = %account.name, instruments = cfg.instruments.len(), "节点行情链路已启动");
        Ok(MdLink {
            gateway,
            stop,
            pump: Mutex::new(Some(pump)),
        })
    }

    pub(crate) fn subscribe(&self, instruments: &[InstrumentId]) -> Result<(), String> {
        self.gateway
            .subscribe(instruments)
            .map_err(|e| e.to_string())
    }

    pub(crate) fn unsubscribe(&self, instruments: &[InstrumentId]) -> Result<(), String> {
        self.gateway
            .unsubscribe(instruments)
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    pub(crate) fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        self.gateway.stop();
        let pump = self.pump.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(handle) = pump {
            // 泵按 200ms 粒度轮询，join 不会把退出路径拖成秒级。
            let _ = handle.join();
        }
    }
}

impl Drop for MdLink {
    fn drop(&mut self) {
        self.stop();
    }
}

/// 行情泵：把网关节点的 tick 转成 `Push::Tick`。
///
/// 主控数据连接一断（`sink` 写线程退出）就停掉本机行情，否则会白白占着
/// CTP 行情席位，还可能因为没人消费把节点内存堆满。
fn spawn_pump(
    gateway: Arc<MdGateway>,
    ticks: crossbeam_channel::Receiver<yixin_core::Tick>,
    sink: PushSink,
    stop: Arc<AtomicBool>,
) -> Result<JoinHandle<()>, String> {
    thread::Builder::new()
        .name("node-md-pump".into())
        .spawn(move || {
            let mut dropped = 0u64;
            loop {
                if stop.load(Ordering::SeqCst) || !sink.is_alive() {
                    break;
                }
                match ticks.recv_timeout(PUMP_SLICE) {
                    Ok(tick) => {
                        if !sink.try_send(Push::Tick(Box::new(tick))) {
                            dropped += 1;
                            if dropped == 1 || dropped % 1_000 == 0 {
                                tracing::warn!(dropped, "行情推送队列已满，正在丢弃 tick");
                            }
                        }
                    }
                    Err(crossbeam_channel::RecvTimeoutError::Timeout) => continue,
                    Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
                }
            }
            if !stop.load(Ordering::SeqCst) {
                tracing::warn!("主控行情数据连接已断开，停止本机行情");
            }
            gateway.stop();
        })
        .map_err(|e| format!("行情泵线程创建失败：{e}"))
}
