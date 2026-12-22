//! 策略交易模块的工厂登记：认领 `sma_cross` / `breakout` / `script` 三类策略。
//!
//! 回测构建与实盘实例管理都经同一注册表分发，保证「回测里怎么跑、实盘就怎么跑」。

use std::collections::HashMap;

use yixin_core::ParamValue;
use yixin_scope_app::dto::StrategyRef;
use yixin_scope_app::error::{AppError, AppResult};
use yixin_scope_app::modules::{Module, StrategyFactory, StrategyFactoryRegistry};
use yixin_scope_app::paths::AppPaths;
use yixin_scope_app::strategy_params::{numeric, over_bool, over_i64, over_lots, param_usize};
use yixin_strategy::{
    BreakoutParams, BreakoutStrategy, PortfolioConfig, ScriptPortfolioStrategy, ScriptStrategy,
    SmaCrossParams, SmaCrossStrategy, Strategy, boxed_portfolio_with, is_portfolio_script,
};

/// 策略交易模块。
pub struct StrategyTradingModule;

impl Module for StrategyTradingModule {
    fn name(&self) -> &'static str {
        "strategy-trading"
    }

    fn register(&self, reg: &mut StrategyFactoryRegistry) {
        reg.register(StrategyTradingFactory);
    }
}

/// 策略交易模块的工厂：只认领内置趋势策略与脚本策略。
struct StrategyTradingFactory;

impl StrategyFactory for StrategyTradingFactory {
    fn kinds(&self) -> &'static [&'static str] {
        &["sma_cross", "breakout", "script"]
    }

    fn build(
        &self,
        spec: &StrategyRef,
        instrument: &str,
        params: &HashMap<String, ParamValue>,
        paths: &AppPaths,
    ) -> AppResult<Option<Box<dyn Strategy>>> {
        // 内置策略只吃数值参数，文本参数一律忽略（它们没有字符串输入）。
        let nums = numeric(params);
        match spec {
            StrategyRef::SmaCross { fast, slow, lots } => {
                let fast = param_usize(&nums, "fast").unwrap_or(*fast);
                let slow = param_usize(&nums, "slow").unwrap_or(*slow);
                // 允许 0：交给 SmaCrossParams 校验报错，保持与静态配置同一口径。
                let lots = over_i64(&nums, "lots", *lots);
                let strategy = SmaCrossStrategy::new(SmaCrossParams {
                    instrument: instrument.to_string(),
                    fast,
                    slow,
                    lots,
                })?;
                Ok(Some(Box::new(strategy)))
            }
            StrategyRef::Breakout { entry, exit, lots } => {
                let entry = param_usize(&nums, "entry").unwrap_or(*entry);
                let exit = param_usize(&nums, "exit").unwrap_or(*exit);
                let lots = over_lots(&nums, "lots", *lots);
                let strategy = BreakoutStrategy::new(BreakoutParams {
                    instrument: instrument.to_string(),
                    entry,
                    exit,
                    lots,
                })?;
                Ok(Some(Box::new(strategy)))
            }
            StrategyRef::Script { name } => {
                let path = paths.strategy_file(name);
                let source = std::fs::read_to_string(&path).map_err(|e| {
                    AppError::Config(format!("读取策略 {} 失败: {e}", path.display()))
                })?;
                // 单合约口径：合约由回测数据集 / 实盘实例决定，脚本不再用自己的参数配置。
                // 这里强制覆盖，避免旧脚本保留的 instrument 默认值与所选合约不一致。
                let mut effective = params.clone();
                effective.insert(
                    "instrument".to_string(),
                    ParamValue::Text(instrument.to_string()),
                );
                // 组合脚本自动识别：定义了 on_bars(ctx, bars) 的脚本按组合层驱动，
                // 经 PortfolioAdapter 装箱（对齐闸门默认要求全腿到齐，可用参数
                // `require_all=0` 放宽为「有腿就动」）；否则按单合约脚本加载。
                if is_portfolio_script(&source)? {
                    let portfolio = ScriptPortfolioStrategy::new(name.clone(), source, effective)?;
                    let require_all = over_bool(&nums, "require_all", true);
                    let cfg = PortfolioConfig { require_all };
                    Ok(Some(boxed_portfolio_with(portfolio, cfg)))
                } else {
                    let strategy = ScriptStrategy::new(name.clone(), source, effective)?;
                    Ok(Some(Box::new(strategy)))
                }
            }
            StrategyRef::Spread { .. }
            | StrategyRef::SpreadOls { .. }
            | StrategyRef::SpreadFixed { .. } => Ok(None),
        }
    }

    fn describe(&self, spec: &StrategyRef) -> Option<String> {
        match spec {
            StrategyRef::SmaCross { .. } => Some("SmaCross".into()),
            StrategyRef::Breakout { .. } => Some("Breakout".into()),
            StrategyRef::Script { name } => Some(format!("Script({name})")),
            StrategyRef::Spread { .. }
            | StrategyRef::SpreadOls { .. }
            | StrategyRef::SpreadFixed { .. } => None,
        }
    }
}

/// 只含策略交易工厂的注册表：模块内服务默认用它，壳层可用完整注册表覆盖。
pub fn default_registry() -> StrategyFactoryRegistry {
    let mut reg = StrategyFactoryRegistry::new();
    StrategyTradingModule.register(&mut reg);
    reg
}
