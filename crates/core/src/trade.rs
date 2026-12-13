//! 成交记录。

use chrono::NaiveDateTime;
use serde::{Deserialize, Serialize};

use crate::instrument::InstrumentId;
use crate::money::Money;
use crate::order::{Direction, Offset, OrderId};
use crate::price::Price;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
pub struct Trade {
    /// 成交编号（CTP TradeID；回测里由引擎自增生成）。
    pub id: String,
    pub order_id: OrderId,
    #[ts(type = "string")]
    pub instrument: InstrumentId,
    /// 归属交易日（夜盘已修正），平今判定与结算依赖它。
    pub trading_day: chrono::NaiveDate,
    pub direction: Direction,
    pub offset: Offset,
    pub price: Price,
    pub qty: i64,
    pub ts: NaiveDateTime,
    /// 本笔手续费（平今/平昨费率可能不同）。
    pub commission: Money,
    /// 本笔平仓实现的盈亏（开仓为 0），用于胜率/盈亏比统计。
    #[serde(default)]
    pub realized_pnl: Money,
    /// 归属组合 ID：从所属订单继承，会话内组账本归集的唯一依据。
    #[serde(default)]
    pub combo: Option<String>,
}
