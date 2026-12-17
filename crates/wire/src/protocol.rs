//! 协议消息定义。
//!
//! 一条连接在握手时声明自己的角色与归属键：控制连接绑定一个账户，
//! 行情连接绑定一个行情组。节点侧按角色决定「这条连接能做什么」，
//! 主控侧据此知道「收到的推送该投给谁」。

use serde::{Deserialize, Serialize};
use yixin_core::{Event, InstrumentId, OrderId, OrderRequest, Tick};
use yixin_scope_gateway_ctp::{TdInstrument, TdSnapshot};

/// 协议版本。主控与节点版本不一致时直接拒绝握手，避免字段错位后误下单。
pub const PROTOCOL_VERSION: u32 = 1;

/// 允许的时钟偏差上限（毫秒）。
///
/// 跨机部署后两边的委托时间、回报时间不再同源，偏差过大会让「按时间排序」
/// 的账本与成交归因整体错位。超过这个值直接拒绝握手，逼运维去校时。
/// 阈值留得比网络单程延迟宽，免得因为一次抖动把好连接拒了。
pub const MAX_CLOCK_SKEW_MS: i64 = 5_000;

/// 值得记一条日志的时钟偏差（毫秒）。
///
/// 两台机器几乎不可能毫秒级对齐，若偏差非零就记日志，每次重连都会刷一条，
/// 把真正的异常淹掉。超过这个量级才提示运维去看 NTP。
pub const CLOCK_SKEW_NOTICE_MS: i64 = 1_000;

/// 连接角色。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// 控制：请求/响应，下单撤单查询。
    Control,
    /// 事件：节点单向推送委托回报与快照。
    Events,
    /// 行情控制：订阅、退订。
    MdControl,
    /// 行情数据：节点单向推送 tick。
    MdTicks,
}

/// 连接的归属键。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Key {
    /// 账户名。
    Account(String),
    /// 主控分配的行情链路编号。
    Md(u64),
}

/// 握手请求。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Hello {
    pub version: u32,
    pub role: Role,
    pub key: Key,
    pub token: String,
    /// 主控侧标识，仅用于节点日志。
    pub client: String,
    /// 主控当前时间（Unix 毫秒），节点用它算时钟偏差。
    ///
    /// 老版本主控不会带这个字段，缺省 0 表示「未提供」，节点跳过校时检查。
    #[serde(default)]
    pub ts_ms: i64,
}

/// 握手应答。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Welcome {
    pub node_id: String,
    pub version: u32,
    pub accounts: Vec<AccountInfo>,
    /// 节点当前时间（Unix 毫秒）。
    #[serde(default)]
    pub ts_ms: i64,
    /// 节点测得的偏差（节点时间 − 主控时间），正数表示节点快。
    #[serde(default)]
    pub clock_skew_ms: i64,
}

/// 节点上的账户概要。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountInfo {
    pub account: String,
    /// 是否已发起启动（不代表已登录，登录由网关心跳反映）。
    pub started: bool,
}

/// 控制请求。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Request {
    /// 保活。
    Ping,
    /// 启动账户网关。
    Start,
    /// 停止账户网关。
    Stop,
    /// 主动查询资金与持仓（也用于驱动网关心跳）。
    Refresh,
    /// 取当前快照。
    Snapshot,
    /// 取柜台合约清单。
    Instruments,
    /// 下单。`cmd` 是主控侧单调递增的指令号，节点据此去重。
    Place { cmd: u64, order: OrderRequest },
    /// 撤单。
    Cancel { cmd: u64, id: OrderId },

    /// 建立行情链路。
    MdOpen { cfg: MdOpen },
    /// 增量订阅。
    MdSubscribe { instruments: Vec<InstrumentId> },
    /// 增量退订。
    MdUnsubscribe { instruments: Vec<InstrumentId> },
    /// 关闭行情链路。
    MdClose,
}

/// 行情链路参数。凭据由节点在本机持有，主控只说明「用哪个资金账号的行」，
/// 口令与前置地址都不上网线。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MdOpen {
    /// 资金账号（CTP 的 user_id）。节点用它找到本地账户并取出行情凭据。
    pub user_id: String,
    pub instruments: Vec<InstrumentId>,
    /// 行情流文件目录，由节点决定，主控留空。
    pub flow_path: String,
    pub drop_stale_ticks: bool,
}

/// 控制响应。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Response {
    Ok,
    Snapshot(Box<TdSnapshot>),
    Instruments(Box<Vec<TdInstrument>>),
    /// 下单结果。`duplicate` 为真表示这条指令之前已经执行过，`order_id` 是历史结果。
    Ack {
        order_id: OrderId,
        duplicate: bool,
    },
    Err {
        message: String,
    },
}

/// 节点单向推送。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Push {
    /// 委托/成交回报。
    Event(Box<Event>),
    /// 周期性快照，主控用它刷新缓存而不必逐次请求。
    Snapshot(Box<TdSnapshot>),
    /// 合约清单就绪。
    Instruments(Box<Vec<TdInstrument>>),
    /// 行情 tick。
    Tick(Box<Tick>),
    /// 保活。事件连接长时间无数据时靠它把读超时区分于真断线。
    Heartbeat { ts_ms: i64 },
    /// 节点提示（登录失败、强制降级等），进主控日志与界面提示。
    Notice { level: String, message: String },
}
