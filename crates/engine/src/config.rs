use chrono::{NaiveDate, NaiveDateTime};
use serde::{Deserialize, Serialize};
use yixin_core::{Money, TradingCalendar};
use yixin_scope_risk::RiskLimits;

/// 回测配置。
#[derive(Debug, Clone)]
pub struct BacktestConfig {
    pub initial_balance: Money,
    /// 市价单滑点（tick），默认 1。
    pub slippage_ticks: i64,
    /// 平仓默认先平今（上期所/能源中心更常见）。
    pub close_today_first: bool,
    /// 是否启用事前风控。
    pub risk: Option<RiskLimits>,
    /// 回测结束时按最后收盘价强平，保证绩效口径完整。
    pub close_positions_at_end: bool,
    pub calendar: TradingCalendar,
    /// 单根 bar 的最大成交比例（占该 bar 成交量）。
    ///
    /// 0 表示不限制（全部成交，旧行为）。多合约下各标的流动性差异大，
    /// 全额成交会高估收益；设为 0.1 表示最多吃掉十分之一成交量。
    pub max_fill_participation: f64,
    /// 对锁保证金优惠比例（0~1）：期货多空对冲部分按比例减免，0 双边足额。
    ///
    /// 只影响本地账户（回测/模拟）；实盘 CTP 由交易所结算组合保证金。
    pub margin_discount: f64,
    /// 蒙特卡洛鲁棒性检验配置；`None` 表示不计算（默认关闭，避免无谓开销）。
    pub monte_carlo: Option<crate::monte_carlo::MonteCarloConfig>,
}

impl Default for BacktestConfig {
    fn default() -> Self {
        BacktestConfig {
            initial_balance: Money::from_yuan(1_000_000.0),
            slippage_ticks: 1,
            close_today_first: true,
            risk: Some(RiskLimits {
                // 回测按 bar 时间判定，历史数据可能不在 session 内，默认不校验时段。
                enforce_sessions: false,
                ..RiskLimits::default()
            }),
            close_positions_at_end: true,
            calendar: TradingCalendar::default(),
            max_fill_participation: 0.0,
            margin_discount: 0.0,
            monte_carlo: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, ts_rs::TS)]
pub struct EquityPoint {
    pub dt: NaiveDateTime,
    pub trading_day: NaiveDate,
    /// 动态权益（元）。
    pub equity: f64,
    pub balance: f64,
    pub unrealized: f64,
    pub margin: f64,
    pub available: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, ts_rs::TS)]
pub struct DailyEquity {
    pub trading_day: NaiveDate,
    pub equity: f64,
    pub pnl: f64,
    pub commission: f64,
    pub trade_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
pub struct LogEntry {
    pub ts: NaiveDateTime,
    pub level: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
pub struct RiskRejectRecord {
    pub ts: NaiveDateTime,
    pub instrument: String,
    pub reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Progress {
    pub processed: usize,
    pub total: usize,
    pub current: Option<NaiveDateTime>,
}

#[derive(Debug, Clone, Serialize, ts_rs::TS)]
pub struct BacktestResult {
    pub metrics: crate::Metrics,
    pub equity: Vec<EquityPoint>,
    pub daily: Vec<DailyEquity>,
    pub trades: Vec<yixin_core::Trade>,
    pub orders: Vec<yixin_core::Order>,
    pub logs: Vec<LogEntry>,
    pub risk_rejects: Vec<RiskRejectRecord>,
    pub final_account: yixin_core::Account,
    pub bars_processed: usize,
    /// Sharpe / 年化收益的 95% bootstrap 置信区间（样本不足时为空）。
    #[serde(default)]
    pub confidence: Option<crate::stats::BootstrapCI>,
    /// 蒙特卡洛鲁棒性检验（未启用时为空）。
    #[serde(default)]
    pub monte_carlo: Option<crate::monte_carlo::MonteCarloStats>,
}
