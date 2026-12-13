//! 模块注册框架：业务模块向框架登记自己提供的策略工厂。
//!
//! 框架只认两件事：模块（[`Module`]）与它登记的策略工厂（[`StrategyFactory`]）。
//! 新增一类策略或一个业务能力时，只需新建模块 crate 并在壳层装配处登记，
//! 回测与实盘交易通过 [`StrategyFactoryRegistry`] 统一分发，不再各自 `match`。

use std::collections::HashMap;

use yixin_core::ParamValue;
use yixin_strategy::Strategy;

use crate::dto::StrategyRef;
use crate::error::{AppError, AppResult};
use crate::paths::AppPaths;

/// 策略工厂：模块只认领自己拥有的 [`StrategyRef`] 变体。
pub trait StrategyFactory: Send + Sync {
    /// 本工厂负责的 [`StrategyRef::kind`] 值。
    fn kinds(&self) -> &'static [&'static str];

    /// 构建策略；不归本工厂管时返回 `Ok(None)`，让注册表继续询问下一个工厂。
    ///
    /// 参数是类型化的：内置策略只取数值项，脚本策略同时能拿到文本参数。
    fn build(
        &self,
        spec: &StrategyRef,
        instrument: &str,
        params: &HashMap<String, ParamValue>,
        paths: &AppPaths,
    ) -> AppResult<Option<Box<dyn Strategy>>>;

    /// 展示名；不归本工厂管时返回 `None`。
    fn describe(&self, spec: &StrategyRef) -> Option<String>;
}

/// 一个可注册模块。
pub trait Module: Send + Sync {
    /// 模块标识，用于日志与启动自检。
    fn name(&self) -> &'static str;

    /// 把本模块提供的策略工厂登记到注册表。
    fn register(&self, reg: &mut StrategyFactoryRegistry);
}

/// 策略工厂注册表。
#[derive(Default)]
pub struct StrategyFactoryRegistry {
    factories: Vec<Box<dyn StrategyFactory>>,
    modules: Vec<&'static str>,
}

impl StrategyFactoryRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// 安装一个业务模块：登记它的策略工厂，并记下模块名。
    ///
    /// 模块名会通过 `list_modules` 下发给前端，前端据此决定显示哪些页面，
    /// 因此「装/卸模块」只需在壳层增删这一行。
    pub fn install<M: Module>(&mut self, module: M) {
        module.register(self);
        self.modules.push(module.name());
    }

    /// 已装配的模块名。
    pub fn modules(&self) -> &[&'static str] {
        &self.modules
    }

    pub fn register<F: StrategyFactory + 'static>(&mut self, factory: F) {
        self.factories.push(Box::new(factory));
    }

    /// 按 [`StrategyRef::kind`] 分发到对应工厂构建策略。
    pub fn build(
        &self,
        spec: &StrategyRef,
        instrument: &str,
        params: &HashMap<String, ParamValue>,
        paths: &AppPaths,
    ) -> AppResult<Box<dyn Strategy>> {
        let kind = spec.kind();
        for factory in &self.factories {
            if !factory.kinds().contains(&kind) {
                continue;
            }
            if let Some(strategy) = factory.build(spec, instrument, params, paths)? {
                return Ok(strategy);
            }
        }
        Err(AppError::Invalid(format!("未注册的策略类型: {kind}")))
    }

    /// 策略展示名：脚本名或内置类型名。
    pub fn describe(&self, spec: &StrategyRef) -> String {
        let kind = spec.kind();
        self.factories
            .iter()
            .filter(|f| f.kinds().contains(&kind))
            .find_map(|f| f.describe(spec))
            .unwrap_or_else(|| kind.to_string())
    }

    /// 已登记的全部策略种类。
    pub fn kinds(&self) -> Vec<&'static str> {
        self.factories
            .iter()
            .flat_map(|f| f.kinds().iter().copied())
            .collect()
    }
}
