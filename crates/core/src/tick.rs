//! 行情快照 Tick。

use chrono::{NaiveDate, NaiveDateTime};
use serde::{Deserialize, Serialize};

use crate::instrument::InstrumentId;
use crate::price::Price;

/// 盘口一档：价格与挂单量。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
pub struct DepthLevel {
    pub price: Price,
    pub volume: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
pub struct Tick {
    #[ts(type = "string")]
    pub instrument: InstrumentId,
    pub trading_day: NaiveDate,
    pub dt: NaiveDateTime,
    pub last: Price,
    pub open: Price,
    pub high: Price,
    pub low: Price,
    pub pre_close: Price,
    pub volume: i64,
    pub open_interest: i64,
    #[serde(default)]
    pub bid1: Option<Price>,
    #[serde(default)]
    pub ask1: Option<Price>,
    #[serde(default)]
    pub limit_up: Option<Price>,
    #[serde(default)]
    pub limit_down: Option<Price>,
    /// 买盘五档（索引 0 为买一）；旧数据没有深度字段时为空。
    #[serde(default)]
    pub bids: Vec<DepthLevel>,
    /// 卖盘五档（索引 0 为卖一）。
    #[serde(default)]
    pub asks: Vec<DepthLevel>,
}

impl PartialEq<InstrumentId> for Tick {
    fn eq(&self, other: &InstrumentId) -> bool {
        &self.instrument == other
    }
}
