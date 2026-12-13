//! 领域模型层：无业务依赖、无 IO，全项目共享。
//!
//! 两条硬约束贯穿本 crate：
//! 1. 价格一律用「最小变动价位整数倍」表示（[`Price`]），杜绝浮点比较与累加漂移；
//! 2. 按日聚合一律用「交易日」[`Bar::trading_day`]，不能用自然日 `dt`。

pub mod account;
pub mod bar;
pub mod diagnostics;
pub mod error;
pub mod event;
pub mod group;
pub mod identity;
pub mod instrument;
pub mod money;
pub mod option;
pub mod order;
pub mod param;
pub mod position;
pub mod price;
pub mod router;
pub mod spec;
pub mod tick;
pub mod time;
pub mod timeframe;
pub mod trade;

pub use account::Account;
pub use bar::Bar;
pub use diagnostics::{
    HealthCheck, HealthLevel, RuntimeCounters, RuntimeMetrics, SystemHealth, global_counters,
    install_global,
};
pub use error::{CoreError, Result};
pub use event::Event;
pub use group::{AccountQty, AccountWeight, AllocationPolicy, GroupOrderRequest};
pub use identity::{AccountId, GlobalOrderId, SessionEvent};
pub use instrument::InstrumentId;
pub use money::Money;
pub use option::{
    OptionCode, OptionGreeks, OptionSpec, OptionType, black76, black76_greeks, implied_volatility,
    years_to_expiry,
};
pub use order::{
    Direction, Offset, Order, OrderId, OrderRequest, OrderStatus, OrderType, OrderUpdate,
};
pub use param::ParamValue;
pub use position::{Position, Side};
pub use price::Price;
pub use router::{OrderRouter, RouterError};
pub use spec::{CommissionRate, InstrumentSpec, Session, SpecSource};
pub use tick::{DepthLevel, Tick};
pub use time::{TradingCalendar, from_ymd_i32, ymd_i32};
pub use timeframe::{Timeframe, floor_to_minutes};
pub use trade::Trade;
