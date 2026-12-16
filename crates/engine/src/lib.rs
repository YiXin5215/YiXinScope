//! 回测/实盘引擎。
//!
//! 三条验收红线：
//! 1. 信号在 T 根收盘产生，成交必须在 T+1 开盘之后（不允许未来函数）；
//! 2. 盈亏/手续费/保证金全部按 tick 整数与分整数计算；
//! 3. 回测与实盘共用同一套账户、风控、策略接口。

pub mod account_book;
pub mod algos;
pub mod backtest;
pub mod compare;
pub mod config;
pub mod errors;
pub mod live;
pub mod matcher;
pub mod metrics;
pub mod monte_carlo;
pub mod optimize;
pub mod report;
pub mod sim;
pub mod specs;
pub mod stats;
pub mod stop;

pub use account_book::AccountBook;
pub use algos::{
    ActiveAlgo, AlgoBook, AlgoKind, AlgoRequest, AlgoSnapshot, AlgoStatus, AlgoView, next_twap_at,
    pov_slice_qty, twap_slice_qty,
};
pub use backtest::BacktestEngine;
pub use compare::{CompareOptions, CompareReport, Mismatch, TradeLeg, compare_trades};
pub use config::{
    BacktestConfig, BacktestResult, DailyEquity, EquityPoint, LogEntry, Progress, RiskRejectRecord,
};
pub use errors::{EngineError, Result};
pub use live::{
    BatchCancelReport, CancelScope, CostBreakdown, LiveConfig, LiveEngine, LiveSnapshot,
    PortfolioGreeks, PositionStopView, ProductContribution, SimRouter, StrategyInstanceView,
    StrategySlot,
};
pub use matcher::{MatchOutcome, PendingOrder};
pub use metrics::{InstrumentAttribution, Metrics, MonthlyReturn};
pub use monte_carlo::{MonteCarloConfig, MonteCarloStats, run_monte_carlo};
pub use optimize::{
    AxisSensitivity, GaConfig, OptResult, ParamGrid, SensitivityPoint, run_genetic,
    run_genetic_opt, run_grid, run_grid_opt, run_random, run_random_opt, sensitivity,
};
pub use report::{ReportMeta, render_html, write_html};
pub use specs::SimpleSpecs;
pub use stats::{
    BOOTSTRAP_BLOCK, BOOTSTRAP_SAMPLES, BootstrapCI, bootstrap_ci, default_bootstrap_ci,
};
pub use stop::{StopLevels, StopRules};
