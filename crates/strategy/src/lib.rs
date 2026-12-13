//! 策略层：引擎只认识 [`Strategy`] trait，Rhai 脚本与原生实现可互换。

pub mod ctx;
pub mod indicators;
pub mod native;
pub mod portfolio;
pub mod script;
pub mod sizing;

use std::collections::HashMap;

use thiserror::Error;
use yixin_core::{Bar, OrderUpdate, ParamValue, Tick, Trade};

pub use ctx::{MAX_POINTS, OrderView, PositionView, SeriesPoint, StrategyCtx};
pub use native::{BreakoutParams, BreakoutStrategy, SmaCrossParams, SmaCrossStrategy};
pub use portfolio::{
    BarSnapshot, PortfolioAdapter, PortfolioConfig, PortfolioCtx, PortfolioStrategy,
    boxed as boxed_portfolio, boxed_with as boxed_portfolio_with,
};
pub use script::{
    ParamKind, ParamSchema, ScriptPortfolioStrategy, ScriptStrategy, is_portfolio_script,
    script_engine, script_param_defaults, script_param_schema,
};
pub use sizing::{risk_lots, vol_target_lots};

#[derive(Debug, Error)]
pub enum StrategyError {
    #[error("脚本编译失败: {0}")]
    Compile(String),

    #[error("脚本运行错误: {0}")]
    Runtime(String),

    #[error("策略参数非法: {0}")]
    InvalidParam(String),

    #[error("策略未初始化: {0}")]
    NotInitialized(String),

    #[error("核心错误: {0}")]
    Core(#[from] yixin_core::CoreError),
}

pub type Result<T, E = StrategyError> = std::result::Result<T, E>;

/// 所有策略的统一接口。引擎只持有 `Box<dyn Strategy>`。
pub trait Strategy: Send {
    fn name(&self) -> &str;

    fn on_init(&mut self, ctx: &mut StrategyCtx) -> Result<()>;

    fn on_bar(&mut self, ctx: &mut StrategyCtx, bar: &Bar) -> Result<()>;

    fn on_tick(&mut self, _ctx: &mut StrategyCtx, _tick: &Tick) -> Result<()> {
        Ok(())
    }

    fn on_order(&mut self, _ctx: &mut StrategyCtx, _update: &OrderUpdate) -> Result<()> {
        Ok(())
    }

    fn on_trade(&mut self, _ctx: &mut StrategyCtx, _trade: &Trade) -> Result<()> {
        Ok(())
    }

    fn on_stop(&mut self, _ctx: &mut StrategyCtx) -> Result<()> {
        Ok(())
    }

    /// 当前参数快照，用于参数扫描结果落库。
    fn params(&self) -> HashMap<String, f64> {
        HashMap::new()
    }

    /// 运行期变量快照：只读展示（仓位、指标值、目标价等），不参与调参。
    ///
    /// 与 [`Strategy::params`] 的区别：参数是外部可覆盖的输入，变量是策略运行
    /// 产出的观测值。按策略作者的声明顺序返回，UI 直接按序渲染。
    fn variables(&self) -> Vec<(String, String)> {
        Vec::new()
    }

    /// 热加载：替换脚本源码/参数（原生策略默认不支持）。
    fn reload(&mut self, _source: &str, _params: &HashMap<String, ParamValue>) -> Result<()> {
        Err(StrategyError::InvalidParam("该策略不支持热加载".into()))
    }
}

/// 变量值展示格式化：保留 4 位小数并去掉尾零，NaN/∞ 显示 "-"。
pub fn fmt_num(x: f64) -> String {
    if !x.is_finite() {
        return "-".to_string();
    }
    let text = format!("{x:.4}");
    let trimmed = text.trim_end_matches('0').trim_end_matches('.');
    if trimmed.is_empty() || trimmed == "-0" {
        "0".to_string()
    } else {
        trimmed.to_string()
    }
}

/// [`fmt_num`] 的可空版本：`None` 显示 "-"。
pub fn fmt_opt(x: Option<f64>) -> String {
    x.map(fmt_num).unwrap_or_else(|| "-".to_string())
}
