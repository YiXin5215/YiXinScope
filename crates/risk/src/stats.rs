//! 报撤单笔数统计：对监管测试「报撤单笔数监测」的量化出口。
//!
//! 计数与频控共用同一批时间窗口（见 [`crate::RiskEngine`]），界面展示的
//! 「近 1 分钟 / 近 1 小时」与本地限流判据天然同源，不会出现两套口径。

use chrono::{NaiveDate, NaiveDateTime};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// 单合约的当日报撤单计数（监管要求按合约维度可查）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct InstrumentStats {
    pub instrument: String,
    /// 当日该合约的报单笔数。
    pub orders_today: u32,
    /// 当日该合约的撤单笔数。
    pub cancels_today: u32,
}

/// 交易笔数快照。`*_today` 为当日累计（跨日由 `RiskEngine::roll_day` 清零），
/// `*_last_min` / `*_last_hour` 为滑动窗口计数。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, TS)]
pub struct RiskStats {
    /// 计数所属交易日；尚未产生任何报单时为 `None`。
    pub day: Option<NaiveDate>,
    /// 当日通过风控并已发往网关的报单笔数。
    pub orders_today: u32,
    /// 当日通过频控的撤单笔数。
    pub cancels_today: u32,
    /// 当日「报单 + 撤单」合计笔数（= `orders_today + cancels_today`）。
    pub requests_today: u32,
    /// 当日报单被本地风控拒绝的笔数（含频控、熔断、资金不足等）。
    pub rejected_today: u32,
    /// 当日撤单被本地风控拒绝的笔数。
    pub cancel_rejected_today: u32,
    /// 当日重复报单笔数（判定窗口内第 2 笔起每笔计 1）。
    pub dup_orders_today: u32,
    /// 当日重复撤单笔数（同一委托号在窗口内重复撤）。
    pub dup_cancels_today: u32,
    /// 重复指令判定窗口（秒）；0 表示关闭。
    pub dup_window_secs: u32,
    pub orders_last_min: u32,
    pub cancels_last_min: u32,
    pub orders_last_hour: u32,
    pub cancels_last_hour: u32,
    /// 生效中的阈值，随快照下发，前端不必再读配置。
    pub max_orders_per_day: u32,
    pub max_cancels_per_day: u32,
    /// 单日「报单 + 撤单」合计上限；0 表示不限制。
    pub max_requests_per_day: u32,
    /// 预警比例（0~1）；0 表示关闭预警。
    pub order_warn_pct: f64,
    pub cancel_warn_pct: f64,
    pub total_warn_pct: f64,
    /// 分合约统计，按合约代码升序；空表示当日尚无报单。
    pub by_instrument: Vec<InstrumentStats>,
    pub last_order_ts: Option<NaiveDateTime>,
    pub last_cancel_ts: Option<NaiveDateTime>,
}
