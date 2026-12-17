//! 实盘/模拟盘事件循环。
//!
//! 与回测共用 [`AccountBook`]、[`RiskEngine`]、[`StrategyCtx`]，区别只有两点：
//! 1. 行情来自外部事件流（CTP 行情/模拟器），不是一次性切片；
//! 2. 订单交给 [`OrderRouter`]（CTP 柜台或 [`SimRouter`]），成交以回报为准。
//!
//! 资金口径由本模块统一维护：`OrderUpdate.filled_qty` 的增量即本次成交手数，
//! 网关只需保证回报里的成交价与累计成交量正确，不需要自己算手续费。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{NaiveDate, NaiveDateTime};
use serde::{Deserialize, Serialize};
use yixin_core::{
    Account, Bar, Direction, Event, InstrumentId, Money, Offset, Order, OrderId, OrderRequest,
    OrderRouter, OrderStatus, OrderType, OrderUpdate, Position, Price, Side, SpecSource, Tick,
    Timeframe, Trade, TradingCalendar, black76_greeks, implied_volatility, years_to_expiry,
};
use yixin_scope_risk::{
    MonitorInput, MonitorLimits, RiskAlert, RiskContext, RiskEngine, RiskLimits, RiskMonitor,
    RiskStats,
};
use yixin_strategy::{OrderView, Strategy, StrategyCtx};

use crate::account_book::AccountBook;
use crate::algos::{
    ActiveAlgo, AlgoBook, AlgoKind, AlgoRequest, AlgoSnapshot, AlgoView, next_twap_at,
    pov_slice_qty, twap_slice_qty,
};
use crate::errors::{EngineError, Result};
use crate::sim::protect_market_order;
use crate::stop::StopRules;

pub use crate::sim::SimRouter;

/// 实盘配置。
#[derive(Debug, Clone)]
pub struct LiveConfig {
    pub initial_balance: Money,
    /// 模拟撮合滑点（tick）；接真实柜台时无影响。
    pub slippage_ticks: i64,
    /// 平仓默认先平今。
    pub close_today_first: bool,
    pub risk: Option<RiskLimits>,
    pub calendar: TradingCalendar,
    pub stop_rules: StopRules,
    /// 独立实时风控监控阈值（保证金占用 / 总敞口 / 集中度 / 日内亏损）。
    pub monitor: MonitorLimits,
    /// 市价单价格保护（tick）：把市价单换成「最新价 ± N tick」的可成交限价。
    ///
    /// CTP 的 AnyPrice 在各交易所表现不一（部分直接拒单、部分按板价成交），
    /// 订单一旦被扫到板价，建仓成本就被严重偏离。0 表示关闭，直接发市价。
    pub market_protect_ticks: i64,
    /// 本地条件单持久化文件；`None` 表示不落盘（测试/演示会话）。
    ///
    /// CTP 柜台不支持通用条件单，止损/条件单只在本地内存里等待触发；
    /// 进程崩溃或重启会让保护单消失。配置该文件后，条件单在每次增删改
    /// 触发时原子落盘，重启后按同一交易日恢复。
    pub conditional_file: Option<PathBuf>,
    /// 算法单持久化文件（`data/orders/<账户>/algos.json`）；`None` 表示不落盘。
    pub algo_file: Option<PathBuf>,
    /// 品种 → 板块映射（来自 `config/products.toml`）；用于板块集中度告警。
    pub sectors: HashMap<String, String>,
    /// 组合预算组：组内实例共享保证金/名义敞口预算，超限停止开仓。
    pub groups: Vec<yixin_scope_risk::GroupBudget>,
    /// 运行指标计数器；`None` 表示不采集（CLI/测试）。
    pub counters: Option<Arc<yixin_core::RuntimeCounters>>,
    /// 本会话驱动策略的 K 线周期（来自 `SessionRequest.period`）。
    ///
    /// 引擎据此丢弃非本会话周期的事件：多周期合成后同一合约可能同时闭合
    /// 1m 与 5m，若都扇出给实例，策略会在一根 5m 里被调用 5 次。
    pub bar_period: yixin_core::Timeframe,
}

impl Default for LiveConfig {
    fn default() -> Self {
        LiveConfig {
            initial_balance: Money::from_yuan(1_000_000.0),
            slippage_ticks: 1,
            close_today_first: true,
            risk: Some(RiskLimits::default()),
            calendar: TradingCalendar::default(),
            stop_rules: StopRules::default(),
            monitor: MonitorLimits::default(),
            market_protect_ticks: 0,
            conditional_file: None,
            algo_file: None,
            sectors: HashMap::new(),
            groups: Vec::new(),
            counters: None,
            bar_period: yixin_core::Timeframe::M1,
        }
    }
}

/// 实盘净值点：按交易日采样，日内多次更新取当日最新权益。
#[derive(Debug, Clone, Serialize, ts_rs::TS)]
pub struct EquitySample {
    pub day: NaiveDate,
    /// 动态权益。
    pub equity: Money,
    /// 静态权益（已实现盈亏 - 手续费）。
    pub balance: Money,
}

/// 单品种的盈亏与成本贡献。
#[derive(Debug, Clone, Serialize, ts_rs::TS)]
pub struct ProductContribution {
    pub product: String,
    /// 平仓已实现盈亏。
    pub realized: Money,
    /// 手续费。
    pub commission: Money,
    /// 成交笔数。
    pub trade_count: usize,
}

impl ProductContribution {
    /// 净贡献 = 已实现盈亏 - 手续费。
    pub fn net(&self) -> Money {
        self.realized - self.commission
    }
}

/// 成本归因汇总：把实盘结果拆成「赚到的 / 花掉的」。
#[derive(Debug, Clone, Serialize, ts_rs::TS)]
pub struct CostBreakdown {
    /// 累计手续费。
    pub commission: Money,
    /// 统计口径的滑点成本（已体现在成交价里，不重复扣减）。
    pub slippage: Money,
    /// 累计已实现盈亏。
    pub realized: Money,
    /// 净贡献 = 已实现 - 手续费。
    pub net: Money,
    /// 按品种拆分，按净贡献降序。
    pub by_product: Vec<ProductContribution>,
}

/// 单个持仓的生效止损止盈阈值。
#[derive(Debug, Clone, Serialize, Deserialize, ts_rs::TS)]
pub struct PositionStopView {
    #[ts(type = "string")]
    pub instrument: InstrumentId,
    pub side: Side,
    pub stop_loss_ticks: i64,
    pub take_profit_ticks: i64,
    pub trailing_ticks: i64,
    /// true=该持仓有独立覆盖；false=继承全局/品种规则。
    pub overridden: bool,
}

/// 实盘快照，供 UI / 监控直接序列化。
#[derive(Debug, Clone, Serialize, ts_rs::TS)]
pub struct LiveSnapshot {
    pub account: Account,
    pub positions: Vec<Position>,
    pub orders: Vec<Order>,
    #[ts(type = "Record<string, number>")]
    pub last_prices: HashMap<InstrumentId, Price>,
    pub halted: bool,
    pub halt_reason: Option<String>,
    pub trading_day: Option<NaiveDate>,
    pub trade_count: usize,
    /// 当日盈亏（权益 − 日初权益），与实时风控的日内亏损判据同口径。
    pub day_pnl: Money,
    /// 日内基准权益：交易日首笔结算时的账户权益，日内亏损进度的分母。
    pub day_start_equity: Money,
    /// 最近成交明细（最多 200 条，新的在后）。
    pub trades: Vec<Trade>,
    /// 最近一笔被本地校验/风控拒绝的原因；下单成功后清空。
    pub last_reject: Option<String>,
    /// 独立风控告警历史（最多 200 条，新的在后）。
    pub alerts: Vec<RiskAlert>,
    /// 报撤单笔数统计（今日 / 近 1 分钟 / 近 1 小时）与生效阈值。
    /// 监管测试「报撤单笔数监测」直接读这里，不另做一套统计。
    pub risk_stats: RiskStats,
    /// 实盘净值曲线（按交易日，最多 2000 点）。
    pub equity_curve: Vec<EquitySample>,
    /// 成本归因（手续费 / 滑点 / 已实现 / 按品种）。
    pub costs: CostBreakdown,
    /// 每个持仓的生效止损止盈（含是否独立覆盖）。
    pub position_stops: Vec<PositionStopView>,
    /// 策略实例列表：状态与实时绩效。
    pub strategy_instances: Vec<StrategyInstanceView>,
    /// 本地算法单（TWAP / POV）父单视图。
    pub algos: Vec<AlgoView>,
    /// 按标的期货聚合的组合希腊字母。
    pub portfolio_greeks: Vec<PortfolioGreeks>,
    /// 本会话实际驱动策略的 K 线周期；`tick` 表示逐笔驱动。
    pub bar_period: String,
}

/// 单个标的期货下的期权组合希腊字母（按手数加权）。
#[derive(Debug, Clone, Default, Serialize, ts_rs::TS)]
pub struct PortfolioGreeks {
    pub underlying: String,
    /// Delta 当量（手）：多头为正、空头为负。
    pub delta_eq: f64,
    pub gamma: f64,
    pub vega: f64,
    pub theta: f64,
    /// 参与聚合的腿数。
    pub legs: usize,
    /// 缺最新价/无法定价被跳过的腿数。
    pub skipped: usize,
}

/// 盯市/日内风控/净值采样的节流间隔：高频 tick 下这些全量重估不必逐笔执行，
/// 1s 定时器事件会兜底，保证金熔断与止损判断的时效要求分别由定时器与
/// tick 级 [`LiveEngine::check_stops`] 保证。
const MAINTENANCE_INTERVAL: Duration = Duration::from_millis(250);

/// 账户级告警（RiskMonitor）与笔数类告警（RiskEngine）合并成一条时间线，
/// 界面只渲染一个列表；超过 200 条丢最早的。
fn merge_alerts(account: &[RiskAlert], count: &[RiskAlert]) -> Vec<RiskAlert> {
    let mut merged = Vec::with_capacity(account.len() + count.len());
    merged.extend_from_slice(account);
    merged.extend_from_slice(count);
    merged.sort_by(|a, b| a.ts.cmp(&b.ts));
    if merged.len() > 200 {
        merged.drain(0..merged.len() - 200);
    }
    merged
}

/// 策略槽：一个实盘策略实例。
///
/// 多实例共享同一账户簿、风控与网关，由 [`LiveEngine`] 把行情/回报逐槽扇出；
/// 单实例出错只停用自身（`enabled = false`），不影响其他实例与会话。
pub struct StrategySlot {
    /// 实例号：引擎在 `add_slot` 时分配；0 是占位，0 号保留给手动/系统单。
    pub id: u64,
    /// 实例名（UI 展示与日志定位）。
    pub name: String,
    /// 策略描述：脚本文件名或内置策略类型名。
    pub desc: String,
    /// 是否参与事件驱动；出错自动停用后可重新启用。
    pub enabled: bool,
    strategy: Box<dyn Strategy>,
    ctx: StrategyCtx,
    /// 是否已成功调用 `on_init`。
    inited: bool,
    /// 实例级累计成交笔数。
    trade_count: usize,
    /// 实例级累计已实现盈亏。
    realized: Money,
    /// 实例级累计手续费。
    commission: Money,
    /// 最后一次事件驱动时刻。
    last_active: Option<NaiveDateTime>,
    /// 策略生效参数快照：`on_init` 后从 [`Strategy::params`] 取，
    /// 脚本策略含脚本默认值与覆盖合并后的结果。
    params: BTreeMap<String, f64>,
    /// 最后一次回调错误：出错即停用实例，并把原因留在这里供 UI 展示。
    last_error: Option<String>,
    /// 本实例订阅的合约：空集合表示接收全部行情（CLI/单实例场景）。
    instruments: HashSet<InstrumentId>,
}

impl StrategySlot {
    /// 创建实例槽；`id` 由 [`LiveEngine::add_slot`] 统一分配。
    pub fn new(
        name: impl Into<String>,
        desc: impl Into<String>,
        enabled: bool,
        strategy: Box<dyn Strategy>,
        specs: Arc<dyn SpecSource>,
    ) -> Self {
        StrategySlot {
            id: 0,
            name: name.into(),
            desc: desc.into(),
            enabled,
            strategy,
            ctx: StrategyCtx::with_specs(specs),
            inited: false,
            trade_count: 0,
            realized: Money::ZERO,
            commission: Money::ZERO,
            last_active: None,
            params: BTreeMap::new(),
            last_error: None,
            instruments: HashSet::new(),
        }
    }

    /// 限定实例订阅的合约：行情/回报之外的事件只投递给相关实例。
    ///
    /// 多实例共享一个会话时，把 A 合约的 bar 发给 B 合约的实例会让 B 用错价格
    /// 定价、错合约下单；这里在入口处过滤，策略侧无需自己判断。
    pub fn with_instruments(mut self, instruments: impl IntoIterator<Item = InstrumentId>) -> Self {
        self.instruments = instruments.into_iter().collect();
        self
    }

    /// 本实例是否关注该合约；未声明订阅集合时接收全部。
    pub fn accepts(&self, instrument: &InstrumentId) -> bool {
        self.instruments.is_empty() || self.instruments.contains(instrument)
    }

    /// 实例订阅的合约集合（用于快照与日志）。
    pub fn instruments(&self) -> &HashSet<InstrumentId> {
        &self.instruments
    }
}

/// 实例视图：快照/接口返回的实例状态与实时绩效。
#[derive(Debug, Clone, Serialize, ts_rs::TS)]
pub struct StrategyInstanceView {
    pub id: u64,
    pub name: String,
    pub desc: String,
    pub enabled: bool,
    pub trade_count: usize,
    /// 累计已实现盈亏。
    pub realized: Money,
    /// 累计手续费。
    pub commission: Money,
    /// 净贡献 = 已实现 − 手续费。
    pub net: Money,
    /// 最后一次事件驱动时刻。
    pub last_active: Option<NaiveDateTime>,
    /// 生效参数（按参数名升序，UI 参数表直接渲染）。
    pub params: BTreeMap<String, f64>,
    /// 运行期变量（只读展示，按策略声明顺序）。
    pub variables: Vec<(String, String)>,
    /// 最后一次回调错误；非空表示实例已被自动停用，需修脚本后热加载重启。
    pub last_error: Option<String>,
}

/// 批量撤单范围。选测项「批量撤单」需要区分「全撤」与「部撤」。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ts_rs::TS)]
#[serde(rename_all = "snake_case")]
pub enum CancelScope {
    /// 全部活动委托。
    All,
    /// 仅该合约的活动委托。
    #[ts(type = "string")]
    Instrument(InstrumentId),
    /// 仅这些委托号（界面勾选）。
    Selected(Vec<OrderId>),
}

/// 批量撤单结果。`throttled > 0` 说明被本地频控中止，界面应提示分批。
#[derive(Debug, Clone, Default, PartialEq, Serialize, ts_rs::TS)]
pub struct BatchCancelReport {
    /// 已发出撤单请求的笔数。
    pub submitted: usize,
    /// 失败笔数（多为已成交或已进入终态）。
    pub failed: usize,
    /// 因频控/日上限而未发出的笔数。
    pub throttled: usize,
    /// 未命中的笔数（委托不存在或已非活动状态）。
    pub skipped: usize,
    /// 中止原因（如触发每秒撤单上限）；`None` 表示全部处理完。
    pub halted_by: Option<String>,
}

pub struct LiveEngine {
    config: LiveConfig,
    specs: Arc<dyn SpecSource>,
    /// 策略实例槽：多实例共享同一账户簿与风控，事件逐槽扇出。
    slots: Vec<StrategySlot>,
    /// 下一个待分配的实例号；0 保留给手动/系统单。
    next_slot_id: u64,
    /// 订单归属：订单号 → 实例号（0 = 手动/系统单，不归属任何实例）。
    order_slot: HashMap<OrderId, u64>,
    /// 最近一次事件时刻，作为手动下单/撤单的时间戳来源。
    now: Option<NaiveDateTime>,
    book: AccountBook,
    risk: Option<RiskEngine>,
    monitor: RiskMonitor,
    router: Arc<dyn OrderRouter>,
    sim: Option<Arc<SimRouter>>,
    orders: HashMap<OrderId, Order>,
    last_prices: HashMap<InstrumentId, Price>,
    stop_peak: HashMap<(InstrumentId, Side), i64>,
    /// 条件单移动止损的市场极值（订单号 → 极值 tick 数），与 stop_peak 互不混用。
    trail_peak: HashMap<OrderId, i64>,
    /// 按「合约 + 方向」覆盖全局/品种止损规则。
    stop_overrides: HashMap<(InstrumentId, Side), crate::stop::StopLevels>,
    day: Option<NaiveDate>,
    trade_seq: u64,
    trade_count: usize,
    trade_log: Vec<Trade>,
    last_reject: Option<String>,
    /// 按交易日采样的净值曲线。
    equity_curve: Vec<EquitySample>,
    /// 按品种累计的已实现盈亏与手续费。
    attribution: HashMap<String, ProductContribution>,
    /// 柜台口径的成本基准（手续费、已实现），仅 CTP 模式有值。
    ///
    /// `sync_from_gateway` 会把本地累计清零，因此成本展示要以柜台值为基准，
    /// 再加上同步之后本地新增的部分，避免「每同步一次成本就归零」。
    gateway_costs: Option<(Money, Money)>,
    stopped: bool,
    /// 自动减仓已执行的交易日：同一交易日只平一次，跨日复位。
    emergency_flattened: Option<NaiveDate>,
    /// 上次盯市/风控维护时刻，用于 tick 路径节流。
    last_maintenance: Option<Instant>,
    /// CTP 模式下的本地条件单：触发前不发往柜台（柜台不支持通用条件单）。
    conditional: BTreeMap<OrderId, Order>,
    /// 本地条件单的递增号，避免与网关订单号冲突。
    next_conditional_id: u64,
    /// 条件单快照是否已尝试恢复（`initialize` 只恢复一次）。
    conditionals_restored: bool,
    /// 恢复快照所属交易日：首个行情事件用于判定是否跨日失效。
    restored_day: Option<NaiveDate>,
    /// 上次条件单落盘时刻（移动止损改价走节流，避免每 tick 写盘）。
    last_conditional_save: Option<Instant>,
    /// 恢复的条件单按实例名暂存，实例真正加入时再绑定实例号。
    pending_slot_orders: HashMap<String, Vec<OrderId>>,
    /// 本地算法单（TWAP / POV）父单集合。
    algo_book: AlgoBook,
    /// 算法单快照是否已尝试恢复（`initialize` 只恢复一次）。
    algos_restored: bool,
    /// 恢复快照所属交易日：首个行情事件用于判定是否跨日失效。
    restored_algo_day: Option<NaiveDate>,
    /// 上次算法单落盘时刻（切片/成交走节流，避免高频写盘）。
    last_algo_save: Option<Instant>,
    /// 节流间隔；测试可注入以便确定性验证。
    #[cfg(test)]
    maintenance_interval: Duration,
}

/// 本地条件单的号段起点：远高于网关自增 id，避免与柜台订单号重叠。
const LOCAL_CONDITIONAL_ID_BASE: OrderId = 1 << 40;

/// 条件单快照版本：结构变更时递增，旧版本快照直接忽略。
const CONDITIONAL_SNAPSHOT_VERSION: u32 = 1;

/// 移动止损改价触发的落盘节流，避免高价差品种每个 tick 都写盘。
const CONDITIONAL_SAVE_INTERVAL: Duration = Duration::from_secs(1);

/// 算法单快照版本。
const ALGO_SNAPSHOT_VERSION: u32 = 1;

/// 算法单落盘节流：切片与成交高频发生，1 秒内最多写一次。
const ALGO_SAVE_INTERVAL: Duration = Duration::from_secs(1);

/// 本地条件单落盘快照。
#[derive(Debug, Serialize, Deserialize)]
struct ConditionalSnapshot {
    version: u32,
    /// 快照所属交易日；缺失时整份快照忽略（无法判断是否已跨日）。
    trading_day: Option<NaiveDate>,
    next_id: u64,
    items: Vec<ConditionalItem>,
}

#[derive(Debug, Serialize, Deserialize)]
struct ConditionalItem {
    order: Order,
    /// 归属策略实例号；0 表示手动/系统单。
    slot: u64,
    /// 归属实例名：恢复时实例号可能因初始化失败而漂移，按名字重新绑定更稳。
    #[serde(default)]
    slot_name: Option<String>,
    /// 移动止损锚定的极值（tick）。
    #[serde(default)]
    trail_peak: Option<i64>,
}

mod algo;
mod conditional;
mod gateway;
mod monitor;
mod orders;
mod report;
mod session;
mod slots;
mod stops;

#[cfg(test)]
mod tests {
    use super::*;
    use yixin_core::{CommissionRate, InstrumentSpec, Offset, OrderType, RouterError};

    /// 账户级告警与笔数预警合成一条时间线，界面只渲染一个列表。
    #[test]
    fn alerts_merge_in_time_order() {
        let base = NaiveDate::from_ymd_opt(2026, 11, 23)
            .unwrap()
            .and_hms_opt(9, 0, 0)
            .unwrap();
        let account = vec![RiskAlert {
            ts: base + chrono::Duration::seconds(5),
            level: yixin_scope_risk::AlertLevel::Warning,
            code: yixin_scope_risk::AlertCode::MarginUsageWarning,
            message: "保证金占用预警".into(),
        }];
        let count = vec![RiskAlert {
            ts: base,
            level: yixin_scope_risk::AlertLevel::Warning,
            code: yixin_scope_risk::AlertCode::OrderCountWarning,
            message: "报单笔数预警".into(),
        }];
        let merged = merge_alerts(&account, &count);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].message, "报单笔数预警", "按时间升序，早的在前");
        assert_eq!(merged[1].message, "保证金占用预警");
    }

    fn spec() -> InstrumentSpec {
        InstrumentSpec {
            id: "SHFE.rb".parse().unwrap(),
            name: "螺纹钢".into(),
            tick_size: 1.0,
            multiplier: 10,
            margin_rate: 0.10,
            commission_open: CommissionRate::Ratio(0.0001),
            commission_close: CommissionRate::Ratio(0.0001),
            commission_close_today: Some(CommissionRate::Ratio(0.0003)),
            session: vec![],
            price_limit_pct: 0.07,
            option: None,
        }
    }

    fn day() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 11, 13).unwrap()
    }

    #[test]
    fn market_orders_get_a_protective_limit_price() {
        let mut buy =
            OrderRequest::market("SHFE.rb".parse().unwrap(), Direction::Buy, Offset::Open, 1);
        protect_market_order(&mut buy, Price(3000), 3);
        assert_eq!(buy.order_type, OrderType::Limit);
        assert_eq!(buy.price, Some(Price(3003)), "买单向上让 3 档");

        let mut sell =
            OrderRequest::market("SHFE.rb".parse().unwrap(), Direction::Sell, Offset::Open, 1);
        protect_market_order(&mut sell, Price(3000), 3);
        assert_eq!(sell.price, Some(Price(2997)), "卖单向下让 3 档");

        // 关闭保护、或本来就是限价单时不能改用户的价格。
        let mut off =
            OrderRequest::market("SHFE.rb".parse().unwrap(), Direction::Buy, Offset::Open, 1);
        protect_market_order(&mut off, Price(3000), 0);
        assert_eq!(off.order_type, OrderType::Market);
        assert_eq!(off.price, None);

        let mut limit = OrderRequest::limit(
            "SHFE.rb".parse().unwrap(),
            Direction::Buy,
            Offset::Open,
            Price(3010),
            1,
        );
        protect_market_order(&mut limit, Price(3000), 3);
        assert_eq!(limit.price, Some(Price(3010)), "限价单不受保护价影响");
    }

    fn bar(minute: u32, o: i64, h: i64, l: i64, c: i64) -> Bar {
        Bar::new(
            "SHFE.rb".parse().unwrap(),
            day(),
            day().and_hms_opt(9, minute, 0).unwrap(),
            Price(o),
            Price(h),
            Price(l),
            Price(c),
            100,
            1000,
        )
    }

    struct Scalper {
        entered: bool,
        exited: bool,
    }

    impl Strategy for Scalper {
        fn name(&self) -> &str {
            "scalper"
        }
        fn on_init(&mut self, ctx: &mut StrategyCtx) -> yixin_strategy::Result<()> {
            ctx.subscribe("SHFE.rb".parse().unwrap());
            Ok(())
        }
        fn on_bar(&mut self, ctx: &mut StrategyCtx, _b: &Bar) -> yixin_strategy::Result<()> {
            let id: InstrumentId = "SHFE.rb".parse().unwrap();
            if !self.entered {
                ctx.buy(&id, 1, OrderType::Market, None);
                self.entered = true;
            } else if !self.exited {
                ctx.close_long(&id, 1, OrderType::Market, None);
                self.exited = true;
            }
            Ok(())
        }
    }

    struct BuyOnce {
        entered: bool,
    }

    impl Strategy for BuyOnce {
        fn name(&self) -> &str {
            "buy_once"
        }
        fn on_init(&mut self, ctx: &mut StrategyCtx) -> yixin_strategy::Result<()> {
            ctx.subscribe("SHFE.rb".parse().unwrap());
            Ok(())
        }
        fn on_bar(&mut self, ctx: &mut StrategyCtx, _b: &Bar) -> yixin_strategy::Result<()> {
            if !self.entered {
                let id: InstrumentId = "SHFE.rb".parse().unwrap();
                ctx.buy(&id, 1, OrderType::Market, None);
                self.entered = true;
            }
            Ok(())
        }
    }

    fn specs() -> Arc<dyn SpecSource> {
        Arc::new(crate::SimpleSpecs::new(vec![spec()]))
    }

    /// 带参数的测试策略：验证实例视图里的参数快照。
    struct Paramed {
        n: f64,
    }

    impl Strategy for Paramed {
        fn name(&self) -> &str {
            "paramed"
        }
        fn on_init(&mut self, ctx: &mut StrategyCtx) -> yixin_strategy::Result<()> {
            ctx.subscribe("SHFE.rb".parse().unwrap());
            Ok(())
        }
        fn on_bar(&mut self, _ctx: &mut StrategyCtx, _b: &Bar) -> yixin_strategy::Result<()> {
            Ok(())
        }
        fn params(&self) -> std::collections::HashMap<String, f64> {
            std::collections::HashMap::from([("n".to_string(), self.n)])
        }
    }

    #[test]
    fn equity_curve_and_cost_attribution() {
        let sim = Arc::new(SimRouter::new(0));
        let mut engine = LiveEngine::new(
            LiveConfig::default(),
            specs(),
            Box::new(BuyOnce { entered: false }),
            sim.clone(),
        )
        .with_sim(sim.clone());

        engine
            .on_event(Event::Bar(bar(1, 3000, 3005, 2995, 3000)))
            .unwrap();
        // 下一根 bar 撮合买单，产生一笔带手续费的成交。
        engine
            .on_event(Event::Bar(bar(2, 3001, 3006, 2996, 3001)))
            .unwrap();

        let snap = engine.snapshot();
        // 同一天只保留一个净值点。
        assert_eq!(snap.equity_curve.len(), 1);
        assert_eq!(snap.equity_curve[0].day, day());
        assert!(snap.equity_curve[0].equity.yuan() > 0.0);

        assert!(snap.costs.commission.yuan() > 0.0, "买入应产生手续费");
        assert_eq!(snap.costs.by_product.len(), 1);
        assert_eq!(snap.costs.by_product[0].product, "rb");
        assert_eq!(snap.costs.by_product[0].trade_count, 1);
        // 只开仓未平仓，已实现盈亏为 0。
        assert_eq!(snap.costs.by_product[0].realized.yuan(), 0.0);
        assert!(snap.costs.net.yuan() < 0.0, "开仓手续费使净贡献为负");
    }

    #[test]
    fn margin_critical_halts_opening() {
        let sim = Arc::new(SimRouter::new(0));
        let mut engine = LiveEngine::new(
            LiveConfig::default(),
            specs(),
            Box::new(BuyOnce { entered: false }),
            sim.clone(),
        )
        .with_sim(sim.clone());

        // 注入 100 手多单（保证金约 30 万），权益仅 10 万 → 占用率 300%。
        let id: InstrumentId = "SHFE.rb".parse().unwrap();
        let mut pos = Position::new(id.clone(), Side::Long);
        pos.add(100, 3000.0);
        engine.sync_gateway_account(Account::new(Money::from_yuan(100_000.0)), vec![pos]);

        engine
            .on_event(Event::Bar(bar(1, 3000, 3005, 2995, 3000)))
            .unwrap();

        let snap = engine.snapshot();
        assert!(snap.halted, "保证金占用 300% 应触发熔断");
        assert!(
            snap.alerts
                .iter()
                .any(|a| a.code == yixin_scope_risk::AlertCode::MarginUsageCritical)
        );
        assert_eq!(sim.pending_count(), 0, "熔断后策略开仓单应被拒绝");
    }

    #[test]
    fn gateway_disconnect_halts_and_reconnect_resumes() {
        let sim = Arc::new(SimRouter::new(0));
        let mut engine = LiveEngine::new(
            LiveConfig::default(),
            specs(),
            Box::new(BuyOnce { entered: false }),
            sim.clone(),
        )
        .with_sim(sim.clone());

        let buy =
            || OrderRequest::market("SHFE.rb".parse().unwrap(), Direction::Buy, Offset::Open, 1);

        // 先喂一根 bar 建立交易日：ctx.now 落在同一天内，
        // 避免 place→check→roll_day 因日切清空熔断（日切清熔断属于日初逻辑）。
        engine
            .on_event(Event::Bar(bar(1, 3000, 3005, 2995, 3000)))
            .unwrap();

        // 断线：熔断并拒绝开仓。
        engine.set_gateway_halt(Some("柜台断线".into()));
        let snap = engine.snapshot();
        assert!(snap.halted, "断线应熔断开仓");
        assert_eq!(snap.halt_reason.as_deref(), Some("柜台断线"));
        assert_eq!(engine.place(buy()).unwrap(), None, "断线期间不得开仓");

        // 重连：解除外部熔断，开仓恢复。
        engine.set_gateway_halt(None);
        assert!(!engine.snapshot().halted, "重连后应恢复开仓");
        assert!(engine.place(buy()).unwrap().is_some());

        // 再次断线 → 再次重连：状态迁移可循环。
        engine.set_gateway_halt(Some("行情断线".into()));
        assert_eq!(engine.snapshot().halt_reason.as_deref(), Some("行情断线"));
        assert_eq!(engine.place(buy()).unwrap(), None);
        engine.set_gateway_halt(None);
        assert!(!engine.snapshot().halted);
    }

    #[test]
    fn margin_halt_survives_gateway_reconnect() {
        // 保证金熔断（Margin 来源）与柜台断线（External 来源）互相独立：
        // 重连解除外部熔断时不得误解除保证金熔断。
        let sim = Arc::new(SimRouter::new(0));
        let mut engine = LiveEngine::new(
            LiveConfig::default(),
            specs(),
            Box::new(BuyOnce { entered: false }),
            sim.clone(),
        )
        .with_sim(sim.clone());

        // 注入 100 手多单（保证金约 30 万），权益仅 10 万 → 占用率 300% → 熔断。
        let id: InstrumentId = "SHFE.rb".parse().unwrap();
        let mut pos = Position::new(id, Side::Long);
        pos.add(100, 3000.0);
        engine.sync_gateway_account(Account::new(Money::from_yuan(100_000.0)), vec![pos]);
        engine
            .on_event(Event::Bar(bar(1, 3000, 3005, 2995, 3000)))
            .unwrap();
        assert!(engine.snapshot().halted, "保证金占用 300% 应触发熔断");

        // 柜台重连（External resume）不应解除 Margin 熔断。
        engine.set_gateway_halt(None);
        let snap = engine.snapshot();
        assert!(snap.halted, "保证金熔断不应被柜台重连解除");
        assert_eq!(
            engine
                .place(OrderRequest::market(
                    "SHFE.rb".parse().unwrap(),
                    Direction::Buy,
                    Offset::Open,
                    1
                ))
                .unwrap(),
            None,
            "保证金熔断期间不得开仓"
        );
    }

    /// 只用订阅、不产生任何委托的策略，便于隔离条件单行为。
    struct Quiet;

    impl Strategy for Quiet {
        fn name(&self) -> &str {
            "quiet"
        }
        fn on_init(&mut self, ctx: &mut StrategyCtx) -> yixin_strategy::Result<()> {
            ctx.subscribe("SHFE.rb".parse().unwrap());
            Ok(())
        }
        fn on_bar(&mut self, _ctx: &mut StrategyCtx, _b: &Bar) -> yixin_strategy::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn local_conditional_order_triggers_on_tick() {
        let tick = |sec: u32, last: i64| Tick {
            instrument: "SHFE.rb".parse().unwrap(),
            trading_day: day(),
            dt: day().and_hms_opt(9, 1, sec).unwrap(),
            last: Price(last),
            open: Price(last),
            high: Price(last),
            low: Price(last),
            pre_close: Price(last),
            volume: 100,
            open_interest: 0,
            bid1: None,
            ask1: None,
            limit_up: None,
            limit_down: None,
            bids: vec![],
            asks: vec![],
        };

        // 不注入 sim → 柜台模式：条件单只能留在本地等 tick 触发。
        let router = Arc::new(SimRouter::new(0));
        let mut engine = LiveEngine::new(
            LiveConfig::default(),
            specs(),
            Box::new(Quiet),
            router.clone(),
        );

        let req = OrderRequest::stop(
            "SHFE.rb".parse().unwrap(),
            Direction::Buy,
            Offset::Open,
            Price(3010),
            1,
        );
        let id = engine.submit(0, req, tick(0, 3000).dt).unwrap().unwrap();
        assert!(engine.conditional.contains_key(&id), "条件单应挂在本地");
        assert_eq!(router.pending_count(), 0, "未触发不得提前发往柜台");

        // 首笔 tick 只建立交易日，不得把盘前挂的条件单当作跨日失效单清掉。
        engine.on_event(Event::Tick(tick(1, 3005))).unwrap();
        assert!(engine.conditional.contains_key(&id), "未及触发价不应触发");
        assert_eq!(router.pending_count(), 0);

        engine.on_event(Event::Tick(tick(2, 3012))).unwrap();
        assert!(
            !engine.conditional.contains_key(&id),
            "触发后应移出条件单表"
        );
        assert_eq!(router.pending_count(), 1, "触发后应转成实单报出");
        let order = engine.orders.get(&id).expect("原条件单应保留可追溯");
        assert_eq!(order.status, OrderStatus::Canceled);
        assert!(
            order.message.as_deref().unwrap_or("").contains("转报 #"),
            "应回写转报结果：{:?}",
            order.message
        );
    }

    #[test]
    fn emergency_stop_cancels_orders_and_only_manual_can_resume() {
        let sim = Arc::new(SimRouter::new(0));
        let mut engine =
            LiveEngine::new(LiveConfig::default(), specs(), Box::new(Quiet), sim.clone())
                .with_sim(sim.clone());
        let instrument: InstrumentId = "SHFE.rb".parse().unwrap();
        engine
            .on_event(Event::Bar(bar(1, 3000, 3005, 2995, 3000)))
            .unwrap();

        let order = || {
            OrderRequest::limit(
                instrument.clone(),
                Direction::Buy,
                Offset::Open,
                Price(3005),
                1,
            )
        };
        let id = engine.place(order()).unwrap().expect("应报出");
        assert_eq!(sim.pending_count(), 1);

        let (cancelled, failed) = engine.emergency_stop("人工急停");
        assert_eq!((cancelled, failed), (1, 0));
        assert_eq!(sim.pending_count(), 0, "急停应撤掉柜台挂单");
        assert_eq!(
            engine.orders.get(&id).unwrap().status,
            OrderStatus::Canceled
        );
        assert!(engine.snapshot().halted);
        assert_eq!(engine.place(order()).unwrap(), None, "急停期间不得开仓");

        // 行情断流熔断与人工急停各自独立：解除急停不得连带解除断流熔断。
        engine.set_market_data_halt(Some("行情断流".into()));
        assert!(engine.resume_manual_halt());
        assert!(engine.snapshot().halted, "断流熔断仍在，不应放行开仓");
        engine.set_market_data_halt(None);
        assert!(!engine.snapshot().halted);
        assert!(
            engine.place(order()).unwrap().is_some(),
            "全部解除后恢复开仓"
        );
    }

    /// 测试用限价开仓单（挂在盘口之上，不会当笔成交）。
    fn open_limit(instrument: &InstrumentId, price: Price) -> OrderRequest {
        OrderRequest::limit(instrument.clone(), Direction::Buy, Offset::Open, price, 1)
    }

    #[test]
    fn cancel_batch_all_cancels_without_halting() {
        let sim = Arc::new(SimRouter::new(0));
        let mut engine =
            LiveEngine::new(LiveConfig::default(), specs(), Box::new(Quiet), sim.clone())
                .with_sim(sim.clone());
        let instrument: InstrumentId = "SHFE.rb".parse().unwrap();
        engine
            .on_event(Event::Bar(bar(1, 3000, 3005, 2995, 3000)))
            .unwrap();
        engine
            .place(open_limit(&instrument, Price(3005)))
            .unwrap()
            .expect("应报出");
        engine
            .place(open_limit(&instrument, Price(3004)))
            .unwrap()
            .expect("应报出");
        assert_eq!(sim.pending_count(), 2);

        let report = engine.cancel_batch(CancelScope::All);
        assert_eq!(report.submitted, 2);
        assert_eq!((report.failed, report.throttled, report.skipped), (0, 0, 0));
        assert!(report.halted_by.is_none());
        assert_eq!(sim.pending_count(), 0, "全撤应清空柜台挂单");
        // 与急停的关键区别：批量撤单不得停开仓。
        assert!(!engine.snapshot().halted, "批量撤单不应联动熔断");
    }

    #[test]
    fn cancel_batch_stops_at_rate_limit() {
        let mut config = LiveConfig::default();
        config.risk = Some(RiskLimits {
            max_cancels_per_sec: 1,
            ..RiskLimits::default()
        });
        let sim = Arc::new(SimRouter::new(0));
        let mut engine =
            LiveEngine::new(config, specs(), Box::new(Quiet), sim.clone()).with_sim(sim.clone());
        let instrument: InstrumentId = "SHFE.rb".parse().unwrap();
        engine
            .on_event(Event::Bar(bar(1, 3000, 3005, 2995, 3000)))
            .unwrap();
        for price in [Price(3005), Price(3004), Price(3003)] {
            engine
                .place(open_limit(&instrument, price))
                .unwrap()
                .expect("应报出");
        }

        let report = engine.cancel_batch(CancelScope::All);
        assert_eq!(report.submitted, 1, "每秒上限 1 笔，只能撤出一笔");
        assert_eq!(report.throttled, 2, "剩余笔数计入频控中止");
        assert!(report.halted_by.is_some(), "应带回中止原因");
    }

    #[test]
    fn cancel_batch_selected_skips_terminal_orders() {
        let sim = Arc::new(SimRouter::new(0));
        let mut engine =
            LiveEngine::new(LiveConfig::default(), specs(), Box::new(Quiet), sim.clone())
                .with_sim(sim.clone());
        let instrument: InstrumentId = "SHFE.rb".parse().unwrap();
        engine
            .on_event(Event::Bar(bar(1, 3000, 3005, 2995, 3000)))
            .unwrap();
        let id = engine
            .place(open_limit(&instrument, Price(3005)))
            .unwrap()
            .expect("应报出");
        engine.cancel(id).unwrap();

        let report = engine.cancel_batch(CancelScope::Selected(vec![id, 9_999]));
        assert_eq!(report.submitted, 0);
        assert_eq!(report.skipped, 2, "已终态与不存在的委托都计入未命中");

        // 按合约过滤：没有该合约挂单时不会误撤。
        let other: InstrumentId = "DCE.m".parse().unwrap();
        let empty = engine.cancel_batch(CancelScope::Instrument(other));
        assert_eq!(empty.submitted, 0);
    }

    #[test]
    fn adopt_gateway_orders_only_adds_missing() {
        let sim = Arc::new(SimRouter::new(0));
        let mut engine = LiveEngine::new(
            LiveConfig::default(),
            specs(),
            Box::new(BuyOnce { entered: false }),
            sim.clone(),
        )
        .with_sim(sim.clone());

        let instrument: InstrumentId = "SHFE.rb".parse().unwrap();
        let local_id = engine
            .place(OrderRequest::market(
                instrument.clone(),
                Direction::Buy,
                Offset::Open,
                1,
            ))
            .unwrap()
            .expect("本地报单应有编号");

        let now = day().and_hms_opt(9, 30, 0).unwrap();
        let legacy = Order {
            id: 7,
            request: OrderRequest::market(instrument.clone(), Direction::Sell, Offset::Close, 2),
            order_ref: "000000000007".into(),
            order_sys_id: Some("sys-7".into()),
            status: OrderStatus::PartiallyFilled,
            filled_qty: 2,
            avg_fill_price: Some(Price(3000)),
            created_at: now,
            updated_at: now,
            message: None,
        };
        engine.adopt_gateway_orders(&[legacy]);

        let snap = engine.snapshot();
        assert_eq!(snap.orders.len(), 2, "应接管柜台遗留委托");
        let adopted = snap.orders.iter().find(|o| o.id == 7).unwrap();
        assert_eq!(adopted.filled_qty, 2);
        assert_eq!(adopted.status, OrderStatus::PartiallyFilled);

        // 本地已有委托不能被柜台口径覆盖，否则成交增量会丢失。
        let override_local = Order {
            id: local_id,
            request: OrderRequest::market(instrument, Direction::Buy, Offset::Open, 1),
            order_ref: "000000000001".into(),
            order_sys_id: None,
            status: OrderStatus::Filled,
            filled_qty: 99,
            avg_fill_price: Some(Price(3000)),
            created_at: now,
            updated_at: now,
            message: None,
        };
        engine.adopt_gateway_orders(&[override_local]);
        let snap = engine.snapshot();
        let local = snap.orders.iter().find(|o| o.id == local_id).unwrap();
        assert_eq!(local.filled_qty, 0);
        assert_eq!(local.status, OrderStatus::Submitted);
    }

    #[test]
    fn sim_router_fills_next_bar() {
        let sim = Arc::new(SimRouter::new(0));
        let mut engine = LiveEngine::new(
            LiveConfig::default(),
            specs(),
            Box::new(Scalper {
                entered: false,
                exited: false,
            }),
            sim.clone(),
        )
        .with_sim(sim.clone());

        engine
            .on_event(Event::Bar(bar(1, 3000, 3005, 2995, 3000)))
            .unwrap();
        assert_eq!(sim.pending_count(), 1, "信号出现在收盘，挂到下一根");
        assert_eq!(engine.snapshot().trade_count, 0);

        engine
            .on_event(Event::Bar(bar(2, 3010, 3020, 3005, 3015)))
            .unwrap();
        assert_eq!(engine.snapshot().trade_count, 1, "买入在第二根开盘成交");
        let id: InstrumentId = "SHFE.rb".parse().unwrap();
        assert_eq!(
            engine.book().position(&id, Side::Long).map(|p| p.qty()),
            Some(1)
        );
        // 平仓信号在第二根收盘产生，此时还未成交
        assert_eq!(sim.pending_count(), 1);

        engine
            .on_event(Event::Bar(bar(3, 3030, 3035, 3025, 3030)))
            .unwrap();
        engine.on_event(Event::Stop).unwrap();
        assert!(engine.is_stopped());
        assert_eq!(engine.snapshot().trade_count, 2);
        assert_eq!(engine.book().position(&id, Side::Long), None);
        assert_eq!(
            engine.book().account().realized_pnl,
            Money::from_yuan(200.0)
        );
    }

    #[test]
    fn stop_loss_triggers_force_close() {
        let sim = Arc::new(SimRouter::new(0));
        let cfg = LiveConfig {
            stop_rules: StopRules {
                stop_loss_ticks: 5,
                take_profit_ticks: 0,
                trailing_ticks: 0,
                ..StopRules::default()
            },
            ..LiveConfig::default()
        };
        let mut engine = LiveEngine::new(
            cfg,
            specs(),
            Box::new(BuyOnce { entered: false }),
            sim.clone(),
        )
        .with_sim(sim.clone());
        let id: InstrumentId = "SHFE.rb".parse().unwrap();

        engine
            .on_event(Event::Bar(bar(1, 3000, 3005, 2995, 3000)))
            .unwrap();
        assert_eq!(sim.pending_count(), 1, "买入信号挂单");

        engine
            .on_event(Event::Bar(bar(2, 3010, 3020, 3005, 3015)))
            .unwrap();
        assert_eq!(
            engine.book().position(&id, Side::Long).map(|p| p.qty()),
            Some(1)
        );
        assert_eq!(sim.pending_count(), 0, "浮盈未触发，无挂单");

        engine
            .on_event(Event::Bar(bar(3, 3005, 3010, 2990, 2990)))
            .unwrap();
        assert_eq!(sim.pending_count(), 1, "浮亏 20 tick 触发止损平仓");

        engine
            .on_event(Event::Bar(bar(4, 2980, 2990, 2970, 2980)))
            .unwrap();
        assert_eq!(engine.book().position(&id, Side::Long), None);
        assert_eq!(engine.snapshot().trade_count, 2);
    }

    #[test]
    fn group_budget_halts_opening() {
        let sim = Arc::new(SimRouter::new(0));
        let cfg = LiveConfig {
            groups: vec![yixin_scope_risk::GroupBudget {
                name: "黑色".into(),
                instruments: vec!["SHFE.rb".into()],
                // 预算极低：任何一手持仓都会越界。
                max_margin_pct: 0.001,
                max_gross_leverage: 0.0,
            }],
            ..LiveConfig::default()
        };
        let mut engine = LiveEngine::new(
            cfg,
            specs(),
            Box::new(BuyOnce { entered: false }),
            sim.clone(),
        )
        .with_sim(sim.clone());
        engine
            .on_event(Event::Bar(bar(1, 3000, 3005, 2995, 3000)))
            .unwrap();
        engine
            .on_event(Event::Bar(bar(2, 3010, 3020, 3005, 3015)))
            .unwrap();
        let snap = engine.snapshot();
        let id: InstrumentId = "SHFE.rb".parse().unwrap();
        assert_eq!(
            engine.book().position(&id, Side::Long).map(|p| p.qty()),
            Some(1),
            "应先有持仓再触发组级预算"
        );
        assert!(snap.halted, "组合预算超限应停止开仓");
        assert!(
            snap.halt_reason
                .as_deref()
                .unwrap_or_default()
                .contains("组合"),
            "熔断理由应指向组合预算，实际 {:?}",
            snap.halt_reason
        );
        assert!(
            snap.alerts
                .iter()
                .any(|a| a.code == yixin_scope_risk::AlertCode::GroupMarginHigh),
            "应产生组级保证金告警"
        );
    }

    #[test]
    fn trailing_stop_triggers_on_pullback() {
        let sim = Arc::new(SimRouter::new(0));
        let cfg = LiveConfig {
            stop_rules: StopRules {
                stop_loss_ticks: 0,
                take_profit_ticks: 0,
                trailing_ticks: 5,
                ..StopRules::default()
            },
            ..LiveConfig::default()
        };
        let mut engine = LiveEngine::new(
            cfg,
            specs(),
            Box::new(BuyOnce { entered: false }),
            sim.clone(),
        )
        .with_sim(sim.clone());
        let id: InstrumentId = "SHFE.rb".parse().unwrap();

        engine
            .on_event(Event::Bar(bar(1, 3000, 3005, 2995, 3000)))
            .unwrap();
        engine
            .on_event(Event::Bar(bar(2, 3010, 3035, 3005, 3030)))
            .unwrap();
        // 浮盈 20 tick，peak=20，未触发
        assert_eq!(
            engine.book().position(&id, Side::Long).map(|p| p.qty()),
            Some(1)
        );
        assert_eq!(sim.pending_count(), 0);

        engine
            .on_event(Event::Bar(bar(3, 3025, 3030, 3020, 3024)))
            .unwrap();
        assert_eq!(sim.pending_count(), 1, "回撤超过 5 tick 触发移动止损");

        engine
            .on_event(Event::Bar(bar(4, 3020, 3025, 3015, 3020)))
            .unwrap();
        assert_eq!(engine.book().position(&id, Side::Long), None);
        assert_eq!(engine.snapshot().trade_count, 2);
    }

    #[test]
    fn per_product_stop_override() {
        let sim = Arc::new(SimRouter::new(0));
        let mut per = std::collections::HashMap::new();
        per.insert(
            "rb".to_string(),
            crate::stop::StopLevels {
                stop_loss_ticks: 1,
                take_profit_ticks: 0,
                trailing_ticks: 0,
            },
        );
        let cfg = LiveConfig {
            stop_rules: StopRules {
                stop_loss_ticks: 5,
                take_profit_ticks: 0,
                trailing_ticks: 0,
                per_product: per,
            },
            ..LiveConfig::default()
        };
        let mut engine = LiveEngine::new(
            cfg,
            specs(),
            Box::new(BuyOnce { entered: false }),
            sim.clone(),
        )
        .with_sim(sim.clone());
        let id: InstrumentId = "SHFE.rb".parse().unwrap();

        engine
            .on_event(Event::Bar(bar(1, 3000, 3005, 2995, 3000)))
            .unwrap();
        engine
            .on_event(Event::Bar(bar(2, 3010, 3015, 3005, 3008)))
            .unwrap();
        // 浮亏 2 tick：全局 5 tick 不触发，但 rb 覆盖为 1 tick 触发
        assert_eq!(sim.pending_count(), 1, "品种覆盖阈值生效");
        assert_eq!(
            engine.book().position(&id, Side::Long).map(|p| p.qty()),
            Some(1),
            "止损平仓单尚未成交"
        );
    }

    #[test]
    fn position_stop_override_takes_precedence() {
        let sim = Arc::new(SimRouter::new(0));
        let cfg = LiveConfig {
            stop_rules: StopRules {
                stop_loss_ticks: 5,
                take_profit_ticks: 0,
                trailing_ticks: 0,
                per_product: Default::default(),
            },
            ..LiveConfig::default()
        };
        let mut engine = LiveEngine::new(
            cfg,
            specs(),
            Box::new(BuyOnce { entered: false }),
            sim.clone(),
        )
        .with_sim(sim.clone());
        let id: InstrumentId = "SHFE.rb".parse().unwrap();

        engine
            .on_event(Event::Bar(bar(1, 3000, 3005, 2995, 3000)))
            .unwrap();
        engine
            .on_event(Event::Bar(bar(2, 3010, 3015, 3005, 3008)))
            .unwrap();
        assert_eq!(sim.pending_count(), 0, "全局 5 tick 未触发");

        engine.set_position_stop(
            id.clone(),
            Side::Long,
            Some(crate::stop::StopLevels {
                stop_loss_ticks: 1,
                take_profit_ticks: 0,
                trailing_ticks: 0,
            }),
        );
        let view = engine
            .snapshot()
            .position_stops
            .into_iter()
            .find(|v| v.instrument == id && v.side == Side::Long)
            .unwrap();
        assert!(view.overridden);
        assert_eq!(view.stop_loss_ticks, 1);

        engine
            .on_event(Event::Bar(bar(3, 3008, 3009, 3006, 3008)))
            .unwrap();
        assert_eq!(sim.pending_count(), 1, "持仓级 1 tick 触发");

        engine.set_position_stop(id.clone(), Side::Long, None);
        let view = engine
            .snapshot()
            .position_stops
            .into_iter()
            .find(|v| v.instrument == id && v.side == Side::Long)
            .unwrap();
        assert!(!view.overridden);
        assert_eq!(view.stop_loss_ticks, 5, "清除后恢复全局规则");
    }

    #[test]
    fn order_update_is_idempotent_by_filled_qty() {
        let sim = Arc::new(SimRouter::new(0));
        let mut engine = LiveEngine::new(
            LiveConfig::default(),
            specs(),
            Box::new(Scalper {
                entered: false,
                exited: false,
            }),
            sim,
        );
        engine
            .on_event(Event::Bar(bar(1, 3000, 3000, 3000, 3000)))
            .unwrap();
        let update = OrderUpdate {
            order_id: 1,
            status: OrderStatus::Filled,
            filled_qty: 1,
            last_price: Some(Price(3000)),
            message: None,
            ts: bar(2, 3000, 3000, 3000, 3000).dt,
            cancel_rejected: false,
        };
        engine.on_event(Event::OrderUpdate(update.clone())).unwrap();
        engine.on_event(Event::OrderUpdate(update)).unwrap();
        assert_eq!(engine.snapshot().trade_count, 1, "重复回报不能重复入账");
    }

    #[test]
    fn tick_maintenance_is_throttled() {
        let sim = Arc::new(SimRouter::new(0));
        let mut engine = LiveEngine::new(
            LiveConfig::default(),
            specs(),
            Box::new(BuyOnce { entered: false }),
            sim.clone(),
        )
        .with_sim(sim.clone());
        // 拉长节流间隔，保证间隔内的 tick 确定性地跳过重估。
        engine.maintenance_interval = Duration::from_secs(3600);
        let id: InstrumentId = "SHFE.rb".parse().unwrap();
        let mut pos = Position::new(id.clone(), Side::Long);
        pos.add(1, 3000.0);
        engine.sync_gateway_account(Account::new(Money::from_yuan(100_000.0)), vec![pos]);

        let tick = |price: i64, sec: u32| Tick {
            instrument: "SHFE.rb".parse().unwrap(),
            trading_day: day(),
            dt: day().and_hms_opt(9, 30, sec).unwrap(),
            last: Price(price),
            open: Price(3000),
            high: Price(price),
            low: Price(3000),
            pre_close: Price(3000),
            volume: 1,
            open_interest: 1,
            bid1: None,
            ask1: None,
            limit_up: None,
            limit_down: None,
            bids: vec![],
            asks: vec![],
        };

        // 第一笔 tick 触发维护：权益按 3100 盯市更新（浮盈 +1000）。
        engine.on_event(Event::Tick(tick(3100, 0))).unwrap();
        let equity1 = engine.book().account().equity.yuan();
        assert!(equity1 > 100_000.0, "首笔 tick 应触发盯市");

        // 节流间隔内后续 tick 跳过盯市：权益保持不变。
        engine.on_event(Event::Tick(tick(3200, 1))).unwrap();
        assert_eq!(
            engine.book().account().equity.yuan(),
            equity1,
            "节流间隔内不应重估"
        );

        // 缩短间隔后下一笔 tick 重新触发维护。
        engine.maintenance_interval = Duration::ZERO;
        engine.on_event(Event::Tick(tick(3300, 2))).unwrap();
        assert!(
            engine.book().account().equity.yuan() > equity1,
            "到期后应恢复盯市"
        );
    }

    #[test]
    fn manual_order_goes_through_risk() {
        let sim = Arc::new(SimRouter::new(0));
        let mut engine = LiveEngine::new(
            LiveConfig::default(),
            specs(),
            Box::new(Scalper {
                entered: true,
                exited: true,
            }),
            sim.clone(),
        );
        let result = engine
            .place(OrderRequest::market(
                "SHFE.rb".parse().unwrap(),
                Direction::Buy,
                Offset::Open,
                1,
            ))
            .unwrap();
        assert!(result.is_some());
        assert_eq!(sim.pending_count(), 1);
        // 平仓手数超过持仓必须被本地拦下
        let bad = engine
            .place(OrderRequest::market(
                "SHFE.rb".parse().unwrap(),
                Direction::Sell,
                Offset::Close,
                5,
            ))
            .unwrap();
        assert!(bad.is_none());
    }

    #[test]
    fn snapshot_serializes() {
        let sim = Arc::new(SimRouter::new(1));
        let engine = LiveEngine::new(
            LiveConfig::default(),
            specs(),
            Box::new(Scalper {
                entered: false,
                exited: false,
            }),
            sim,
        );
        let json = serde_json::to_string(&engine.snapshot()).unwrap();
        assert!(json.contains("\"trade_count\":0"));
    }

    #[test]
    fn missing_spec_is_rejected() {
        let sim = Arc::new(SimRouter::new(0));
        let mut engine = LiveEngine::new(
            LiveConfig::default(),
            Arc::new(crate::SimpleSpecs::default()),
            Box::new(Scalper {
                entered: false,
                exited: false,
            }),
            sim,
        );
        engine
            .on_event(Event::Bar(bar(1, 3000, 3000, 3000, 3000)))
            .unwrap();
        assert!(engine.snapshot().orders.is_empty());
    }

    #[test]
    fn sim_router_cancel_removes_pending() {
        let sim = SimRouter::new(0);
        let id = sim
            .place_order(OrderRequest::limit(
                "SHFE.rb".parse().unwrap(),
                Direction::Buy,
                Offset::Open,
                Price(2900),
                1,
            ))
            .unwrap();
        assert_eq!(sim.pending_count(), 1);
        sim.cancel_order(id).unwrap();
        assert_eq!(sim.pending_count(), 0);
        assert!(sim.cancel_order(id).is_err());
    }

    #[test]
    fn gateway_sync_adds_long_option_premium_to_equity() {
        let mut option_spec = spec();
        option_spec.id = "CZCE.TA701P5500".parse().unwrap();
        option_spec.tick_size = 0.5;
        option_spec.multiplier = 5;
        option_spec.option = Some(yixin_core::OptionSpec {
            option_type: yixin_core::OptionType::Put,
            strike_price: 5500.0,
            underlying: "CZCE.TA701".parse().unwrap(),
            expiry_date: None,
            sell_margin_rate: None,
        });
        let sim = Arc::new(SimRouter::new(0));
        let mut engine = LiveEngine::new(
            LiveConfig::default(),
            Arc::new(crate::SimpleSpecs::new(vec![option_spec])),
            Box::new(BuyOnce { entered: false }),
            sim.clone(),
        );

        let mut pos = Position::new("CZCE.TA701P5500".parse().unwrap(), Side::Long);
        pos.yesterday_qty = 10;
        pos.avg_price = 42.0;

        // 柜台口径：买方权利金已扣光、position_profit=0，权益只剩 88 元现金。
        let mut account = Account::new(Money::from_yuan(88.0));
        account.balance = Money::from_yuan(88.0);
        account.margin = Money::ZERO;
        account.unrealized_pnl = Money::ZERO;
        account.recompute_equity();

        engine.sync_gateway_account(account, vec![pos]);
        let snap = engine.snapshot();
        // 权益 = 现金 88 + 期权买方市值 42×5×10 = 2188。
        assert_eq!(snap.account.equity, Money::from_yuan(2188.0));
        assert_eq!(snap.account.unrealized_pnl, Money::ZERO);
        // 可用 = 权益 − 保证金（权利金按成本冻结）= 88，与柜台现金一致。
        assert_eq!(snap.account.available, Money::from_yuan(88.0));
    }

    #[test]
    fn gateway_display_account_marks_long_option_market_value() {
        let mut option_spec = spec();
        option_spec.id = "CZCE.TA701P5500".parse().unwrap();
        option_spec.tick_size = 0.5;
        option_spec.multiplier = 5;
        option_spec.option = Some(yixin_core::OptionSpec {
            option_type: yixin_core::OptionType::Put,
            strike_price: 5500.0,
            underlying: "CZCE.TA701".parse().unwrap(),
            expiry_date: None,
            sell_margin_rate: None,
        });
        let sim = Arc::new(SimRouter::new(0));
        let mut engine = LiveEngine::new(
            LiveConfig::default(),
            Arc::new(crate::SimpleSpecs::new(vec![option_spec])),
            Box::new(BuyOnce { entered: false }),
            sim,
        );
        // 最新价 50（tick 0.5 → Price 100），卖方成本价 42。
        engine.last_prices.insert(
            "CZCE.TA701P5500".parse().unwrap(),
            Price::from_f64(50.0, 0.5),
        );

        let mut pos = Position::new("CZCE.TA701P5500".parse().unwrap(), Side::Long);
        pos.yesterday_qty = 10;
        pos.avg_price = 42.0;

        // 柜台口径：只有 88 元现金，买方市值与浮盈都不在账户里。
        let mut account = Account::new(Money::from_yuan(88.0));
        account.balance = Money::from_yuan(88.0);
        account.recompute_equity();
        engine.adjust_gateway_account(&mut account, &[pos]);

        // 权益 = 现金 88 + 市值 50×5×10 = 2588；浮盈 = (50−42)×5×10 = 400。
        assert_eq!(account.equity, Money::from_yuan(2588.0));
        assert_eq!(account.unrealized_pnl, Money::from_yuan(400.0));
        // 买方市值计入冻结，可用仍等于柜台现金。
        assert_eq!(account.frozen, Money::from_yuan(2500.0));
        assert_eq!(account.available, Money::from_yuan(88.0));
    }

    /// 首根 bar 返回错误，用于验证单实例故障只停用自身。
    struct Broken;

    impl Strategy for Broken {
        fn name(&self) -> &str {
            "broken"
        }
        fn on_init(&mut self, _ctx: &mut StrategyCtx) -> yixin_strategy::Result<()> {
            Ok(())
        }
        fn on_bar(&mut self, _ctx: &mut StrategyCtx, _b: &Bar) -> yixin_strategy::Result<()> {
            Err(yixin_strategy::StrategyError::Runtime(
                "实例故障演练".into(),
            ))
        }
    }

    fn view<'a>(views: &'a [StrategyInstanceView], id: u64) -> &'a StrategyInstanceView {
        views
            .iter()
            .find(|v| v.id == id)
            .unwrap_or_else(|| panic!("实例 #{id} 应存在"))
    }

    #[test]
    fn two_slots_trade_and_attribute_independently() {
        let sim = Arc::new(SimRouter::new(0));
        // 主策略空转，另挂两个 BuyOnce 实例：各下 1 手买单，下一根 bar 成交。
        let mut engine = LiveEngine::new(
            LiveConfig::default(),
            specs(),
            Box::new(Scalper {
                entered: true,
                exited: true,
            }),
            sim.clone(),
        )
        .with_sim(sim.clone());
        let s2 = engine
            .add_slot(StrategySlot::new(
                "实例A",
                "buy_once",
                true,
                Box::new(BuyOnce { entered: false }),
                specs(),
            ))
            .unwrap();
        let s3 = engine
            .add_slot(StrategySlot::new(
                "实例B",
                "buy_once",
                true,
                Box::new(BuyOnce { entered: false }),
                specs(),
            ))
            .unwrap();
        assert_eq!((s2, s3), (2, 3), "实例号从主策略之后递增");

        engine
            .on_event(Event::Bar(bar(1, 3000, 3005, 2995, 3000)))
            .unwrap();
        assert_eq!(sim.pending_count(), 2, "两个实例各提交一笔买单");

        engine
            .on_event(Event::Bar(bar(2, 3001, 3006, 2996, 3001)))
            .unwrap();
        let views = engine.snapshot().strategy_instances;
        assert_eq!(views.len(), 3);
        assert_eq!(view(&views, 1).trade_count, 0, "空转主策略无成交");
        assert_eq!(view(&views, 2).trade_count, 1, "实例A 成交入账");
        assert_eq!(view(&views, 3).trade_count, 1, "实例B 成交入账");
        assert!(view(&views, 2).commission.yuan() > 0.0);
        assert!(view(&views, 2).last_active.is_some());
    }

    #[test]
    fn disabled_slot_skips_events() {
        let sim = Arc::new(SimRouter::new(0));
        let mut engine = LiveEngine::new(
            LiveConfig::default(),
            specs(),
            Box::new(Scalper {
                entered: true,
                exited: true,
            }),
            sim.clone(),
        )
        .with_sim(sim.clone());
        let id = engine
            .add_slot(StrategySlot::new(
                "暂停实例",
                "buy_once",
                false,
                Box::new(BuyOnce { entered: false }),
                specs(),
            ))
            .unwrap();

        engine
            .on_event(Event::Bar(bar(1, 3000, 3005, 2995, 3000)))
            .unwrap();
        assert_eq!(sim.pending_count(), 0, "禁用实例不下单");

        engine.set_slot_enabled(id, true).unwrap();
        engine
            .on_event(Event::Bar(bar(2, 3000, 3005, 2995, 3000)))
            .unwrap();
        assert_eq!(sim.pending_count(), 1, "启用后恢复驱动");
    }

    #[test]
    fn slot_error_disables_only_itself() {
        let sim = Arc::new(SimRouter::new(0));
        let mut engine = LiveEngine::new(
            LiveConfig::default(),
            specs(),
            Box::new(Scalper {
                entered: true,
                exited: true,
            }),
            sim.clone(),
        )
        .with_sim(sim.clone());
        engine
            .add_slot(StrategySlot::new(
                "故障实例",
                "broken",
                true,
                Box::new(Broken),
                specs(),
            ))
            .unwrap();
        engine
            .add_slot(StrategySlot::new(
                "健康实例",
                "buy_once",
                true,
                Box::new(BuyOnce { entered: false }),
                specs(),
            ))
            .unwrap();

        engine
            .on_event(Event::Bar(bar(1, 3000, 3005, 2995, 3000)))
            .unwrap();
        let views = engine.snapshot().strategy_instances;
        assert!(!view(&views, 2).enabled, "故障实例被自动停用");
        assert!(view(&views, 3).enabled, "健康实例不受影响");
        assert_eq!(sim.pending_count(), 1, "健康实例正常下单");
    }

    #[test]
    fn remove_and_reload_slot() {
        let sim = Arc::new(SimRouter::new(0));
        let mut engine = LiveEngine::new(
            LiveConfig::default(),
            specs(),
            Box::new(Scalper {
                entered: true,
                exited: true,
            }),
            sim.clone(),
        )
        .with_sim(sim.clone());
        let id = engine
            .add_slot(StrategySlot::new(
                "可替换实例",
                "buy_once",
                true,
                Box::new(BuyOnce { entered: false }),
                specs(),
            ))
            .unwrap();

        // 热加载：换成 Scalper，描述更新、统计清零、状态重新启用。
        engine
            .reload_slot(
                id,
                Box::new(Scalper {
                    entered: false,
                    exited: false,
                }),
                "scalper",
            )
            .unwrap();
        let views = engine.snapshot().strategy_instances;
        assert_eq!(view(&views, id).desc, "scalper");
        assert!(view(&views, id).enabled);

        engine
            .on_event(Event::Bar(bar(1, 3000, 3005, 2995, 3000)))
            .unwrap();
        assert_eq!(sim.pending_count(), 1, "热加载后的新策略正常驱动");

        // 移除后事件不再驱动该实例。
        engine.remove_slot(id).unwrap();
        assert!(engine.remove_slot(id).is_err(), "重复移除应报不存在");
        let views = engine.snapshot().strategy_instances;
        assert!(views.iter().all(|v| v.id != id));
    }

    #[test]
    fn slot_view_reports_effective_params() {
        let sim = Arc::new(SimRouter::new(0));
        let mut engine = LiveEngine::new(
            LiveConfig::default(),
            specs(),
            Box::new(BuyOnce { entered: false }),
            sim.clone(),
        )
        .with_sim(sim.clone());
        let id = engine
            .add_slot(StrategySlot::new(
                "参数实例",
                "paramed",
                true,
                Box::new(Paramed { n: 20.0 }),
                specs(),
            ))
            .unwrap();
        let views = engine.snapshot().strategy_instances;
        assert_eq!(
            view(&views, id).params.get("n"),
            Some(&20.0),
            "视图带出生效参数"
        );

        engine
            .reload_slot(id, Box::new(Paramed { n: 40.0 }), "paramed")
            .unwrap();
        let views = engine.snapshot().strategy_instances;
        assert_eq!(
            view(&views, id).params.get("n"),
            Some(&40.0),
            "热加载后参数快照刷新"
        );
    }

    /// 不接柜台的桩路由：让条件单留在引擎本地（与 CTP 模式一致）。
    struct NullRouter;

    impl OrderRouter for NullRouter {
        fn place_order(&self, _req: OrderRequest) -> std::result::Result<OrderId, RouterError> {
            Ok(1)
        }

        fn cancel_order(&self, _id: OrderId) -> std::result::Result<(), RouterError> {
            Ok(())
        }
    }

    fn conditional_engine(path: &std::path::Path) -> LiveEngine {
        let mut config = LiveConfig::default();
        config.conditional_file = Some(path.to_path_buf());
        LiveEngine::empty(config, specs(), Arc::new(NullRouter))
    }

    fn stop_order() -> OrderRequest {
        OrderRequest::stop(
            "SHFE.rb".parse().unwrap(),
            Direction::Sell,
            Offset::Open,
            Price(2900),
            1,
        )
    }

    /* ------------------------------ 算法单 ------------------------------ */

    use crate::algos::AlgoStatus;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    /// 可控网关：`fail` 为 true 时下单失败（模拟风控/柜台拒单）。
    struct AlgoRouter {
        next: AtomicU64,
        fail: AtomicBool,
    }

    impl AlgoRouter {
        fn new() -> Self {
            AlgoRouter {
                next: AtomicU64::new(0),
                fail: AtomicBool::new(false),
            }
        }
    }

    impl OrderRouter for AlgoRouter {
        fn place_order(&self, _req: OrderRequest) -> std::result::Result<OrderId, RouterError> {
            if self.fail.load(Ordering::SeqCst) {
                return Err(RouterError::Rejected("模拟拒单".into()));
            }
            Ok(self.next.fetch_add(1, Ordering::SeqCst) + 1)
        }

        fn cancel_order(&self, _id: OrderId) -> std::result::Result<(), RouterError> {
            Ok(())
        }
    }

    fn algo_config() -> LiveConfig {
        LiveConfig {
            risk: Some(RiskLimits {
                enforce_sessions: false,
                ..RiskLimits::default()
            }),
            ..LiveConfig::default()
        }
    }

    fn algo_request(kind: AlgoKind, total_qty: i64) -> AlgoRequest {
        AlgoRequest {
            instrument: "SHFE.rb2601".parse().unwrap(),
            side: Side::Long,
            offset: Offset::Open,
            total_qty,
            kind,
        }
    }

    fn algo_bar(minute: u32) -> Bar {
        Bar::new(
            "SHFE.rb2601".parse().unwrap(),
            day(),
            day().and_hms_opt(9, minute, 0).unwrap(),
            Price(3000),
            Price(3005),
            Price(2995),
            Price(3000),
            100,
            1000,
        )
    }

    #[test]
    fn twap_slices_on_schedule_and_completes() {
        let sim = Arc::new(SimRouter::new(0));
        let mut engine = LiveEngine::empty(algo_config(), specs(), sim.clone()).with_sim(sim);
        engine.on_event(Event::Bar(algo_bar(1))).unwrap();
        let id = engine
            .spawn_algo(algo_request(
                AlgoKind::Twap {
                    slices: 5,
                    interval_secs: 60,
                },
                5,
            ))
            .unwrap();

        let first = &engine.snapshot().algos[0];
        assert_eq!(first.id, id);
        assert_eq!(first.children, 1, "创建后立即发出首刀");

        // 逐分钟推进：每根 bar 先撮合上一刀，再按间隔发下一刀。
        for minute in 2..=6 {
            engine.on_event(Event::Bar(algo_bar(minute))).unwrap();
        }
        let view = &engine.snapshot().algos[0];
        assert_eq!(view.children, 5, "共 5 刀");
        assert_eq!(view.filled_qty, 5, "5 手全部成交");
        assert_eq!(view.status, AlgoStatus::Completed);
        assert_eq!(view.done_reason.as_deref(), Some("completed"));
    }

    #[test]
    fn pov_caps_child_by_opponent_depth() {
        let router = Arc::new(AlgoRouter::new());
        let mut engine = LiveEngine::empty(algo_config(), specs(), router);
        let tick = |asks: Vec<yixin_core::DepthLevel>| Tick {
            instrument: "SHFE.rb2601".parse().unwrap(),
            trading_day: day(),
            dt: day().and_hms_opt(9, 1, 30).unwrap(),
            last: Price(3000),
            open: Price(3000),
            high: Price(3000),
            low: Price(3000),
            pre_close: Price(3000),
            volume: 100,
            open_interest: 0,
            bid1: None,
            ask1: None,
            limit_up: None,
            limit_down: None,
            bids: vec![],
            asks,
        };
        engine.on_event(Event::Tick(tick(vec![]))).unwrap();
        let id = engine
            .spawn_algo(algo_request(
                AlgoKind::Pov {
                    participation_pct: 0.2,
                },
                10,
            ))
            .unwrap();
        assert_eq!(engine.snapshot().algos[0].children, 0, "无盘口不发单");

        engine
            .on_event(Event::Tick(tick(vec![yixin_core::DepthLevel {
                price: Price(3001),
                volume: 10,
            }])))
            .unwrap();
        let orders = engine.snapshot().orders;
        let child = orders
            .iter()
            .find(|o| o.request.algo.as_deref() == Some(id.to_string().as_str()))
            .expect("POV 应发出子单");
        assert_eq!(child.request.qty, 2, "对手 10 手 × 20% = 2 手");
    }

    #[test]
    fn algo_reject_suspends_and_resume_continues() {
        let router = Arc::new(AlgoRouter::new());
        router.fail.store(true, Ordering::SeqCst);
        let mut engine = LiveEngine::empty(algo_config(), specs(), router.clone());
        engine.on_event(Event::Bar(algo_bar(1))).unwrap();
        let id = engine
            .spawn_algo(algo_request(
                AlgoKind::Twap {
                    slices: 5,
                    interval_secs: 60,
                },
                10,
            ))
            .unwrap();
        let view = &engine.snapshot().algos[0];
        assert_eq!(view.status, AlgoStatus::Halted);
        assert!(
            view.done_reason
                .as_deref()
                .unwrap_or("")
                .starts_with("halted")
        );

        // 网关恢复后人工恢复父单：继续切片。
        router.fail.store(false, Ordering::SeqCst);
        engine.resume_algo(id).unwrap();
        let view = &engine.snapshot().algos[0];
        assert_eq!(view.status, AlgoStatus::Active);
        assert_eq!(view.children, 1, "恢复后重新发出子单");
    }

    #[test]
    fn algo_snapshot_roundtrip_and_cross_day_cancel() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("algos.json");
        let make = || {
            let mut config = algo_config();
            config.algo_file = Some(path.clone());
            LiveEngine::empty(config, specs(), Arc::new(AlgoRouter::new()))
        };
        let mut a = make();
        a.on_event(Event::Bar(algo_bar(1))).unwrap();
        a.spawn_algo(algo_request(
            AlgoKind::Twap {
                slices: 5,
                interval_secs: 60,
            },
            5,
        ))
        .unwrap();
        assert!(path.exists(), "算法单应原子落盘");

        let mut b = make();
        b.initialize().unwrap();
        let restored = &b.snapshot().algos[0];
        assert_eq!(restored.total_qty, 5);
        assert_eq!(restored.status, AlgoStatus::Active);

        // 跨交易日：整批失效。
        let next = day() + chrono::Duration::days(1);
        let next_bar = Bar::new(
            "SHFE.rb2601".parse().unwrap(),
            next,
            next.and_hms_opt(9, 1, 0).unwrap(),
            Price(3000),
            Price(3005),
            Price(2995),
            Price(3000),
            100,
            1000,
        );
        b.on_event(Event::Bar(next_bar)).unwrap();
        let expired = &b.snapshot().algos[0];
        assert_eq!(expired.status, AlgoStatus::Canceled);
        assert!(
            expired
                .done_reason
                .as_deref()
                .unwrap_or("")
                .contains("跨交易日"),
            "跨日应失效：{:?}",
            expired.done_reason
        );
    }

    #[test]
    fn greeks_skip_missing_price() {
        use yixin_core::{OptionSpec, OptionType};
        let underlying: InstrumentId = "SHFE.rb2601".parse().unwrap();
        let opt_id: InstrumentId = "SHFE.rb2601C3000".parse().unwrap();
        let mut uspec = spec();
        uspec.id = underlying.clone();
        let mut ospec = spec();
        ospec.id = opt_id.clone();
        let expiry = day() + chrono::Duration::days(30);
        ospec.option = Some(OptionSpec {
            option_type: OptionType::Call,
            strike_price: 3000.0,
            underlying: underlying.clone(),
            expiry_date: Some(expiry),
            sell_margin_rate: None,
        });
        let specs: Arc<dyn SpecSource> = Arc::new(crate::SimpleSpecs::new(vec![uspec, ospec]));
        let mut engine = LiveEngine::empty(algo_config(), specs, Arc::new(AlgoRouter::new()));
        let mut pos = Position::new(opt_id.clone(), Side::Long);
        pos.today_qty = 1;
        pos.avg_price = 100.0;
        pos.margin = Money::from_yuan(10_000.0);
        engine.sync_gateway_account(Account::new(Money::from_yuan(1_000_000.0)), vec![pos]);
        engine.now = Some(day().and_hms_opt(10, 0, 0).unwrap());

        let t = years_to_expiry(expiry, day());
        let g = black76_greeks(3000.0, 3000.0, t, 0.02, 0.2, OptionType::Call).unwrap();
        engine.last_prices.insert(underlying.clone(), Price(3000));
        engine
            .last_prices
            .insert(opt_id.clone(), Price::from_f64(g.price, 1.0));
        let greeks = engine.portfolio_greeks();
        assert_eq!(greeks.len(), 1);
        assert_eq!(greeks[0].legs, 1);
        // 平值看涨 delta 约 0.5 手当量。
        assert!(
            greeks[0].delta_eq > 0.4 && greeks[0].delta_eq < 0.6,
            "delta_eq={}",
            greeks[0].delta_eq
        );

        // 缺期权最新价：跳过并计数，不用成本价兜底。
        engine.last_prices.remove(&opt_id);
        let skipped = engine.portfolio_greeks();
        assert_eq!(skipped[0].legs, 0);
        assert_eq!(skipped[0].skipped, 1);
    }

    #[test]
    fn conditional_orders_survive_restart_on_same_day() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("conditional.json");
        let mut engine = conditional_engine(&path);
        engine
            .on_event(Event::Bar(bar(1, 3000, 3005, 2995, 3000)))
            .unwrap();
        let id = engine.place(stop_order()).unwrap().expect("条件单应被接受");
        assert_eq!(engine.snapshot().orders.len(), 1);
        assert!(path.exists(), "条件单应原子落盘");

        let mut restored = conditional_engine(&path);
        restored.initialize().unwrap();
        let orders = restored.snapshot().orders;
        assert_eq!(orders.len(), 1, "重启后条件单应恢复");
        assert_eq!(orders[0].id, id);
        assert_eq!(orders[0].status, OrderStatus::Submitted);

        // 同一交易日的首个事件不能把恢复的条件单清掉。
        restored
            .on_event(Event::Bar(bar(2, 3000, 3005, 2995, 3000)))
            .unwrap();
        let orders = restored.snapshot().orders;
        assert_eq!(orders.len(), 1);
        assert_eq!(orders[0].status, OrderStatus::Submitted);
    }

    #[test]
    fn restored_conditional_expires_across_trading_days() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("conditional.json");
        let created = day().and_hms_opt(9, 0, 0).unwrap();
        let snapshot = ConditionalSnapshot {
            version: CONDITIONAL_SNAPSHOT_VERSION,
            trading_day: Some(day().pred_opt().unwrap()),
            next_id: 1,
            items: vec![ConditionalItem {
                order: Order {
                    id: LOCAL_CONDITIONAL_ID_BASE + 1,
                    request: stop_order(),
                    order_ref: "C000001".into(),
                    order_sys_id: None,
                    status: OrderStatus::Submitted,
                    filled_qty: 0,
                    avg_fill_price: None,
                    created_at: created,
                    updated_at: created,
                    message: Some("条件单待触发".into()),
                },
                slot: 0,
                slot_name: None,
                trail_peak: None,
            }],
        };
        std::fs::write(&path, serde_json::to_vec_pretty(&snapshot).unwrap()).unwrap();

        let mut engine = conditional_engine(&path);
        engine.initialize().unwrap();
        assert_eq!(engine.snapshot().orders.len(), 1, "恢复后先可见");

        engine
            .on_event(Event::Bar(bar(1, 3000, 3005, 2995, 3000)))
            .unwrap();
        let orders = engine.snapshot().orders;
        assert_eq!(orders.len(), 1);
        assert_eq!(orders[0].status, OrderStatus::Canceled, "跨交易日应失效");

        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"items\": []"), "失效后应从快照移除: {text}");
    }

    #[test]
    fn cancelling_conditional_updates_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("conditional.json");
        let mut engine = conditional_engine(&path);
        engine
            .on_event(Event::Bar(bar(1, 3000, 3005, 2995, 3000)))
            .unwrap();
        let id = engine.place(stop_order()).unwrap().unwrap();
        engine.cancel(id).unwrap();

        let mut restored = conditional_engine(&path);
        restored.initialize().unwrap();
        assert!(
            restored.snapshot().orders.is_empty(),
            "撤掉的条件单不应恢复"
        );
    }

    #[test]
    fn restored_conditional_rebinds_slot_by_instance_name() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("conditional.json");
        let created = day().and_hms_opt(9, 0, 0).unwrap();
        let order_id = LOCAL_CONDITIONAL_ID_BASE + 1;
        let snapshot = ConditionalSnapshot {
            version: CONDITIONAL_SNAPSHOT_VERSION,
            trading_day: Some(day()),
            next_id: 1,
            items: vec![ConditionalItem {
                order: Order {
                    id: order_id,
                    request: stop_order(),
                    order_ref: "C000001".into(),
                    order_sys_id: None,
                    status: OrderStatus::Submitted,
                    filled_qty: 0,
                    avg_fill_price: None,
                    created_at: created,
                    updated_at: created,
                    message: Some("条件单待触发".into()),
                },
                // 旧会话的实例号：本次会话实例号可能不同，必须按名字重绑。
                slot: 9,
                slot_name: Some("实例A".into()),
                trail_peak: None,
            }],
        };
        std::fs::write(&path, serde_json::to_vec_pretty(&snapshot).unwrap()).unwrap();

        let mut engine = conditional_engine(&path);
        engine.initialize().unwrap();
        let slot_id = engine
            .add_slot(StrategySlot::new(
                "实例A",
                "buy_once",
                true,
                Box::new(BuyOnce { entered: true }),
                specs(),
            ))
            .unwrap();
        assert_eq!(engine.order_slot.get(&order_id), Some(&slot_id));
    }
}
