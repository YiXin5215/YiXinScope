//! 统一事件枚举：回测与实盘共用同一套下游处理。
//!
//! 这是「回测赚钱、实盘亏钱」的最大防线：撮合层之上只认这几个事件。

use chrono::NaiveDateTime;
use serde::{Deserialize, Serialize};

use crate::bar::Bar;
use crate::order::OrderUpdate;
use crate::tick::Tick;
use crate::trade::Trade;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Event {
    /// 分钟线闭合。
    Bar(Bar),
    Tick(Tick),
    /// 已报/部成/全成/已撤/拒单。
    OrderUpdate(OrderUpdate),
    Trade(Trade),
    /// 定时任务（收盘平仓、结算等）。
    Timer(NaiveDateTime),
    Stop,
}
