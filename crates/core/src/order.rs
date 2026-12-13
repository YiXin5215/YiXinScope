//! 订单模型与状态机。

use chrono::NaiveDateTime;
use serde::{Deserialize, Serialize};

use crate::instrument::InstrumentId;
use crate::price::Price;

pub type OrderId = u64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ts_rs::TS)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Buy,
    Sell,
}

impl Direction {
    /// 多头方向为 +1，空头为 -1。
    pub fn sign(self) -> i64 {
        match self {
            Direction::Buy => 1,
            Direction::Sell => -1,
        }
    }

    pub fn opposite(self) -> Direction {
        match self {
            Direction::Buy => Direction::Sell,
            Direction::Sell => Direction::Buy,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Direction::Buy => "buy",
            Direction::Sell => "sell",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ts_rs::TS)]
#[serde(rename_all = "snake_case")]
pub enum Offset {
    Open,
    /// 平仓（交易所优先今仓或昨仓，由柜台决定）。
    Close,
    /// 平今（上期所/能源中心必填）。
    CloseToday,
    /// 平昨。
    CloseYesterday,
}

impl Offset {
    pub fn is_close(self) -> bool {
        !matches!(self, Offset::Open)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Offset::Open => "open",
            Offset::Close => "close",
            Offset::CloseToday => "close_today",
            Offset::CloseYesterday => "close_yesterday",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ts_rs::TS)]
#[serde(rename_all = "snake_case")]
pub enum OrderType {
    /// 限价单：挂单等待，可部分成交。
    Limit,
    /// 市价单：实盘会先转成「最新价 ± N tick」的保护限价。
    Market,
    /// 条件单：最新价触及 `stop_price` 后转为市价单。
    Stop,
    /// 条件限价单：触后转为 `price` 的限价单。
    StopLimit,
    /// 立即成交剩余撤销。CTP 用「IOC + 数量条件 AV」表达。
    #[serde(rename = "fak")]
    FAK,
    /// 全部成交否则撤销。CTP 用「IOC + 数量条件 CV」表达。
    #[serde(rename = "fok")]
    FOK,
}

impl OrderType {
    /// 是否需要先满足触发价才发往市场。
    pub fn is_conditional(self) -> bool {
        matches!(self, OrderType::Stop | OrderType::StopLimit)
    }

    /// 是否必须携带限价（`price`）。
    pub fn needs_limit_price(self) -> bool {
        matches!(
            self,
            OrderType::Limit | OrderType::StopLimit | OrderType::FAK | OrderType::FOK
        )
    }
}

/// 策略/UI 发出的下单意图。价格用 tick 整数；市价单 `price = None`。
///
/// 刻意**不含** `account` 字段：账户归属由「请求进入哪个会话」保证，本类型
/// 同时被回测、引擎、网关与策略上下文复用，加字段会破坏回测等价性与旧流水回放
/// （见架构方案 §4.2 与 ADR；跨层需要携带时用 `SessionOrder { account, req }` 包装）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
pub struct OrderRequest {
    #[ts(type = "string")]
    pub instrument: InstrumentId,
    pub direction: Direction,
    pub offset: Offset,
    pub price: Option<Price>,
    /// 条件单触发价（`Stop` / `StopLimit` 必填）；其余类型必须为空。
    #[serde(default)]
    pub stop_price: Option<Price>,
    /// 移动止损回撤距离（tick 数）：`Stop` 单携带时变为移动止损单。
    ///
    /// 多头止损触发价随市场新高抬升（极值 − 回撤），空头随新低下移；
    /// 为空时是固定触发价的普通止损单。回测/模拟通道全量支持，
    /// CTP 柜台委托按普通止损单提交（触发价不跟随行情移动）。
    #[serde(default)]
    #[ts(optional)]
    pub trailing_ticks: Option<i64>,
    /// 委托有效期（GTD）：到期仍未成交自动撤销。仅回测/模拟通道生效。
    #[serde(default)]
    #[ts(optional)]
    pub valid_until: Option<NaiveDateTime>,
    pub qty: i64,
    pub order_type: OrderType,
    /// 归属组合 ID（前端标签，仅本地组账本归集用）；普通单为空。
    #[serde(default)]
    pub combo: Option<String>,
    /// 归属算法单 ID（本地 TWAP/POV 父单的子单标记）；普通单为空。
    #[serde(default)]
    #[ts(optional)]
    pub algo: Option<String>,
    /// 冰山单可见量（手）：`Some(n)` 表示每批最多暴露 `n` 手，一批成交后
    /// 以同价自动补挂下一批；`None` = 普通整单。
    ///
    /// 客户端拆单语义，不新增 [`OrderType`]：撮合仍按限价单处理，
    /// 对外订单状态始终是整体订单，内部补挂不产生独立成交回调。
    #[serde(default)]
    #[ts(optional)]
    pub display_qty: Option<u64>,
}

impl OrderRequest {
    /// 打上组合标签：成交会从所属订单继承该标签，供本地组账本归集。
    pub fn with_combo(mut self, combo: Option<String>) -> Self {
        self.combo = combo;
        self
    }

    /// 设为移动止损单：`trailing` 为回撤距离（tick 数，非负）。
    pub fn with_trailing(mut self, trailing: i64) -> Self {
        self.trailing_ticks = Some(trailing.max(0));
        self
    }

    /// 设置委托有效期（GTD）：到期仍未成交自动撤销。
    pub fn with_valid_until(mut self, ts: NaiveDateTime) -> Self {
        self.valid_until = Some(ts);
        self
    }

    /// 设为冰山单：可见量 `qty` 手，一批成交后同价补挂下一批。
    /// `qty` 为 0 或 ≥ 总量时退化为普通整单（返回 `None`）。
    pub fn with_display_qty(mut self, qty: u64) -> Self {
        self.display_qty = (qty > 0 && qty < self.qty as u64).then_some(qty);
        self
    }
    pub fn limit(
        instrument: InstrumentId,
        direction: Direction,
        offset: Offset,
        price: Price,
        qty: i64,
    ) -> Self {
        OrderRequest {
            instrument,
            direction,
            offset,
            price: Some(price),
            stop_price: None,
            trailing_ticks: None,
            valid_until: None,
            qty,
            order_type: OrderType::Limit,
            combo: None,
            algo: None,
            display_qty: None,
        }
    }

    /// 条件单：最新价触及 `stop_price` 后按市价发单。
    pub fn stop(
        instrument: InstrumentId,
        direction: Direction,
        offset: Offset,
        stop_price: Price,
        qty: i64,
    ) -> Self {
        OrderRequest {
            instrument,
            direction,
            offset,
            price: None,
            stop_price: Some(stop_price),
            trailing_ticks: None,
            valid_until: None,
            qty,
            order_type: OrderType::Stop,
            combo: None,
            algo: None,
            display_qty: None,
        }
    }

    /// 条件限价单：触及 `stop_price` 后转为 `price` 的限价单。
    pub fn stop_limit(
        instrument: InstrumentId,
        direction: Direction,
        offset: Offset,
        stop_price: Price,
        price: Price,
        qty: i64,
    ) -> Self {
        OrderRequest {
            instrument,
            direction,
            offset,
            price: Some(price),
            stop_price: Some(stop_price),
            trailing_ticks: None,
            valid_until: None,
            qty,
            order_type: OrderType::StopLimit,
            combo: None,
            algo: None,
            display_qty: None,
        }
    }

    /// 立即成交剩余撤销。
    pub fn fak(
        instrument: InstrumentId,
        direction: Direction,
        offset: Offset,
        price: Price,
        qty: i64,
    ) -> Self {
        OrderRequest {
            instrument,
            direction,
            offset,
            price: Some(price),
            stop_price: None,
            trailing_ticks: None,
            valid_until: None,
            qty,
            order_type: OrderType::FAK,
            combo: None,
            algo: None,
            display_qty: None,
        }
    }

    /// 全部成交否则撤销。
    pub fn fok(
        instrument: InstrumentId,
        direction: Direction,
        offset: Offset,
        price: Price,
        qty: i64,
    ) -> Self {
        OrderRequest {
            instrument,
            direction,
            offset,
            price: Some(price),
            stop_price: None,
            trailing_ticks: None,
            valid_until: None,
            qty,
            order_type: OrderType::FOK,
            combo: None,
            algo: None,
            display_qty: None,
        }
    }

    pub fn market(
        instrument: InstrumentId,
        direction: Direction,
        offset: Offset,
        qty: i64,
    ) -> Self {
        OrderRequest {
            instrument,
            direction,
            offset,
            price: None,
            stop_price: None,
            trailing_ticks: None,
            valid_until: None,
            qty,
            order_type: OrderType::Market,
            combo: None,
            algo: None,
            display_qty: None,
        }
    }

    /// 触发后的可执行委托：条件单 → 市价/限价，其余原样返回。
    pub fn triggered(&self) -> Option<OrderRequest> {
        if !self.order_type.is_conditional() {
            return None;
        }
        let mut out = self.clone();
        out.stop_price = None;
        out.order_type = if self.order_type == OrderType::StopLimit {
            OrderType::Limit
        } else {
            OrderType::Market
        };
        Some(out)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ts_rs::TS)]
#[serde(rename_all = "snake_case")]
pub enum OrderStatus {
    /// 本地已生成，尚未发往柜台。
    Pending,
    /// 已发出，等待柜台应答。
    Submitted,
    /// 交易所已接受，挂单中。
    Accepted,
    PartiallyFilled,
    Filled,
    Canceled,
    Rejected,
    /// 断线恢复后状态未知，需以柜台查询结果覆盖。
    Unknown,
}

impl OrderStatus {
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            OrderStatus::Filled | OrderStatus::Canceled | OrderStatus::Rejected
        )
    }

    pub fn is_active(self) -> bool {
        matches!(
            self,
            OrderStatus::Pending
                | OrderStatus::Submitted
                | OrderStatus::Accepted
                | OrderStatus::PartiallyFilled
        )
    }

    pub fn as_str(self) -> &'static str {
        match self {
            OrderStatus::Pending => "pending",
            OrderStatus::Submitted => "submitted",
            OrderStatus::Accepted => "accepted",
            OrderStatus::PartiallyFilled => "partially_filled",
            OrderStatus::Filled => "filled",
            OrderStatus::Canceled => "canceled",
            OrderStatus::Rejected => "rejected",
            OrderStatus::Unknown => "unknown",
        }
    }
}

/// 本地订单记录（柜台单号与本地单号对齐的唯一载体）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
pub struct Order {
    pub id: OrderId,
    pub request: OrderRequest,
    /// 本地报单引用（CTP OrderRef），重启后必须从存储恢复，否则撞号。
    pub order_ref: String,
    /// 交易所委托号（撤单必需）。
    pub order_sys_id: Option<String>,
    pub status: OrderStatus,
    pub filled_qty: i64,
    pub avg_fill_price: Option<Price>,
    pub created_at: NaiveDateTime,
    pub updated_at: NaiveDateTime,
    pub message: Option<String>,
}

impl Order {
    pub fn remaining_qty(&self) -> i64 {
        (self.request.qty - self.filled_qty).max(0)
    }
}

/// 委托状态变化推送。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
pub struct OrderUpdate {
    pub order_id: OrderId,
    pub status: OrderStatus,
    pub filled_qty: i64,
    pub last_price: Option<Price>,
    pub message: Option<String>,
    pub ts: NaiveDateTime,
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    #[test]
    fn terminal_and_active() {
        assert!(OrderStatus::Filled.is_terminal());
        assert!(!OrderStatus::PartiallyFilled.is_terminal());
        assert!(OrderStatus::PartiallyFilled.is_active());
        assert!(OrderStatus::Rejected.is_terminal());
    }

    #[test]
    fn direction_sign() {
        assert_eq!(Direction::Buy.sign(), 1);
        assert_eq!(Direction::Sell.sign(), -1);
        assert_eq!(Direction::Buy.opposite(), Direction::Sell);
    }

    #[test]
    fn remaining_never_negative() {
        let o = Order {
            id: 1,
            request: OrderRequest::market(
                InstrumentId::new("SHFE", "rb2601"),
                Direction::Buy,
                Offset::Open,
                2,
            ),
            order_ref: "000001".into(),
            order_sys_id: None,
            status: OrderStatus::Filled,
            filled_qty: 2,
            avg_fill_price: Some(Price(3500)),
            created_at: NaiveDate::from_ymd_opt(2026, 11, 13)
                .unwrap()
                .and_hms_opt(9, 0, 0)
                .unwrap(),
            updated_at: NaiveDate::from_ymd_opt(2026, 11, 13)
                .unwrap()
                .and_hms_opt(9, 0, 0)
                .unwrap(),
            message: None,
        };
        assert_eq!(o.remaining_qty(), 0);
    }
}
