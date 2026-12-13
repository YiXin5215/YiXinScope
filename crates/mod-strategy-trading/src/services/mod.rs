//! 策略交易模块的业务服务：回测、优化、策略管理、回放。

mod backtest;
mod optimization;
mod replay;
mod strategy;

pub use backtest::BacktestService;
pub use optimization::{OptimizationService, metrics_of};
pub use replay::{ReplayPlan, ReplayService, TickReplayPlan};
pub use strategy::StrategyService;
