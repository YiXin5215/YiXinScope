//! 持仓级止损止盈规则（服务端强制平仓，不依赖策略代码）。
//!
//! 阈值统一用「tick 数」表达，与 [`yixin_core::Price`] 的整数域一致，避免浮点误差：
//! 多头浮盈 tick = 最新价 tick - 开仓价 tick；空头取反。
//! 全部为 0（或 <= 0）表示禁用。
//!
//! 支持全局默认阈值，并按品种代码（如 `rb`、`au`）覆盖，命中则优先使用品种档。

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// 一组止损止盈阈值，作为全局默认或某品种的覆盖档。
#[derive(Debug, Clone, Default, Serialize, Deserialize, TS)]
pub struct StopLevels {
    /// 止损：浮亏达到该 tick 数触发市价平仓（0 = 禁用）。
    pub stop_loss_ticks: i64,
    /// 止盈：浮盈达到该 tick 数触发市价平仓（0 = 禁用）。
    pub take_profit_ticks: i64,
    /// 移动止损：从持仓期间最高浮盈回撤该 tick 数触发市价平仓（0 = 禁用）。
    pub trailing_ticks: i64,
}

impl StopLevels {
    pub fn is_enabled(&self) -> bool {
        self.stop_loss_ticks > 0 || self.take_profit_ticks > 0 || self.trailing_ticks > 0
    }
}

/// 全局止损止盈规则。字段均可在 `config/app.toml` 的 `[stop]` 段覆盖。
///
/// `deny_unknown_fields`：拼错的键必须报错，否则止损规则会被静默跳过。
#[derive(Debug, Clone, Default, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct StopRules {
    /// 全局默认止损（tick），对未在 [`StopRules::per_product`] 中覆盖的品种生效。
    pub stop_loss_ticks: i64,
    /// 全局默认止盈（tick）。
    pub take_profit_ticks: i64,
    /// 全局默认移动止损（tick）。
    pub trailing_ticks: i64,
    /// 按品种覆盖（key 为品种代码，如 `rb`、`au`），命中则优先于全局默认。
    #[serde(default)]
    pub per_product: HashMap<String, StopLevels>,
}

impl StopRules {
    pub fn is_disabled(&self) -> bool {
        if self.stop_loss_ticks > 0 || self.take_profit_ticks > 0 || self.trailing_ticks > 0 {
            return false;
        }
        self.per_product.values().all(|l| !l.is_enabled())
    }

    /// 解析某品种的生效阈值：优先 [`StopRules::per_product`] 覆盖，否则全局默认。
    pub fn levels_for(&self, product: &str) -> (i64, i64, i64) {
        match self.per_product.get(product) {
            Some(l) => (l.stop_loss_ticks, l.take_profit_ticks, l.trailing_ticks),
            None => (
                self.stop_loss_ticks,
                self.take_profit_ticks,
                self.trailing_ticks,
            ),
        }
    }
}
