use serde::{Deserialize, Serialize};
use ts_rs::TS;
use yixin_core::{InstrumentSpec, Money, Price};

/// 预警比例默认值：用到配额的 80% 时提示一次。
pub const DEFAULT_WARN_PCT: f64 = 0.8;

/// 重复报单判定窗口默认值（秒）；0 关闭重复报单监测。
pub const DEFAULT_DUP_WINDOW_SECS: u32 = 60;

/// 单日「报单 + 撤单」合计笔数默认上限（= 报单 2000 + 撤单 500）。
pub const DEFAULT_MAX_REQUESTS_PER_DAY: u32 = 2_500;

fn default_warn_pct() -> f64 {
    DEFAULT_WARN_PCT
}

fn default_dup_window_secs() -> u32 {
    DEFAULT_DUP_WINDOW_SECS
}

fn default_max_requests_per_day() -> u32 {
    DEFAULT_MAX_REQUESTS_PER_DAY
}

/// 风控阈值（全部可在 `config/risk.toml` 覆盖）。
///
/// `deny_unknown_fields`：拼错的键必须报错，不能静默沿用默认值。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct RiskLimits {
    /// 单笔最大手数。
    pub max_order_qty: i64,
    /// 单合约净持仓上限。
    pub max_position_qty: i64,
    /// 单日最大亏损（元），触发后禁止开仓。
    pub max_daily_loss: f64,
    /// 单日最大报单笔数。
    pub max_orders_per_day: u32,
    /// 单日最大撤单笔数（防止高频撤单被交易所处罚）。
    pub max_cancels_per_day: u32,
    /// 单日「报单 + 撤单」合计笔数上限（监管报备 F-TH-02 口径）；0 关闭。
    ///
    /// 口径：当日通过本地风控、已发往柜台的报单笔数 + 已提交的撤单笔数，
    /// 不含被本地风控拒绝的指令；跨交易日清零。
    #[serde(default = "default_max_requests_per_day")]
    pub max_requests_per_day: u32,
    /// 合计笔数预警比例（0~1）；0 关闭。
    #[serde(default = "default_warn_pct")]
    pub total_warn_pct: f64,
    /// 报单笔数预警比例（0~1，如 0.8 = 用到 80% 时预警）；0 关闭。
    /// 预警只提示不拦截，真正的硬约束仍是 `max_orders_per_day`。
    #[serde(default = "default_warn_pct")]
    pub order_warn_pct: f64,
    /// 撤单笔数预警比例；0 关闭。
    #[serde(default = "default_warn_pct")]
    pub cancel_warn_pct: f64,
    /// 重复报单判定窗口（秒）：窗口内「合约+方向+开平+价格+数量」
    /// 完全相同的指令计为重复；0 关闭。
    #[serde(default = "default_dup_window_secs")]
    pub dup_window_secs: u32,
    /// 每秒最大报单笔数（交易所/柜台流控的硬约束）；<= 0 关闭。
    pub max_orders_per_sec: u32,
    /// 每秒最大撤单笔数；<= 0 关闭。
    pub max_cancels_per_sec: u32,
    /// 限价单相对最新价的最大偏离（比例，如 0.02 = 2%）。
    pub max_price_deviation_pct: f64,
    /// 是否校验交易时段。
    pub enforce_sessions: bool,
    /// 命中哪些熔断时自动市价平仓（取值 `margin` / `daily_loss`）；空 = 永不自动平仓。
    #[serde(default)]
    pub emergency_flatten_on: Vec<String>,
}

impl Default for RiskLimits {
    fn default() -> Self {
        RiskLimits {
            max_order_qty: 100,
            max_position_qty: 500,
            max_daily_loss: 50_000.0,
            max_orders_per_day: 2_000,
            max_cancels_per_day: 500,
            max_requests_per_day: DEFAULT_MAX_REQUESTS_PER_DAY,
            total_warn_pct: DEFAULT_WARN_PCT,
            order_warn_pct: DEFAULT_WARN_PCT,
            cancel_warn_pct: DEFAULT_WARN_PCT,
            dup_window_secs: DEFAULT_DUP_WINDOW_SECS,
            // 期货交易所普遍限制每秒 5~20 笔；默认取更保守的 5 笔/秒。
            max_orders_per_sec: 5,
            max_cancels_per_sec: 10,
            max_price_deviation_pct: 0.05,
            enforce_sessions: true,
            emergency_flatten_on: Vec::new(),
        }
    }
}

impl RiskLimits {
    /// 校验阈值合法性，返回第一条不合法项的描述。
    ///
    /// 重点拦「静默失效」：`max_daily_loss` 的熔断判据是 `cents() > 0`，
    /// 负数等于永久关闭日亏损熔断；`NaN` 与任何数比较都为假，同样会关掉判据。
    pub fn validate(&self) -> Result<(), String> {
        if self.max_order_qty <= 0 {
            return Err(format!(
                "risk.max_order_qty 必须大于 0，当前 {}",
                self.max_order_qty
            ));
        }
        if self.max_position_qty <= 0 {
            return Err(format!(
                "risk.max_position_qty 必须大于 0，当前 {}",
                self.max_position_qty
            ));
        }
        if !self.max_daily_loss.is_finite() || self.max_daily_loss < 0.0 {
            return Err(format!(
                "risk.max_daily_loss 必须是有限的非负数（元），当前 {}",
                self.max_daily_loss
            ));
        }
        if !self.max_price_deviation_pct.is_finite() || self.max_price_deviation_pct < 0.0 {
            return Err(format!(
                "risk.max_price_deviation_pct 必须是有限的非负数，当前 {}",
                self.max_price_deviation_pct
            ));
        }
        for (name, pct) in [
            ("risk.total_warn_pct", self.total_warn_pct),
            ("risk.order_warn_pct", self.order_warn_pct),
            ("risk.cancel_warn_pct", self.cancel_warn_pct),
        ] {
            if !pct.is_finite() || !(0.0..=1.0).contains(&pct) {
                return Err(format!("{name} 必须是 0~1 之间的有限数，当前 {pct}"));
            }
        }
        Ok(())
    }
}

/// 校验所需的实时上下文，由引擎/交易服务提供。
#[derive(Debug, Clone, Copy)]
pub struct RiskContext<'a> {
    pub spec: Option<&'a InstrumentSpec>,
    pub last_price: Option<Price>,
    /// 该合约当前净持仓（多-空，绝对值参与上限判断）。
    pub net_position: i64,
    pub available: Money,
    /// 当日盈亏（含浮盈，分）。
    pub day_pnl: Money,
    pub now: chrono::NaiveDateTime,
}

impl<'a> RiskContext<'a> {
    pub fn new(now: chrono::NaiveDateTime) -> Self {
        RiskContext {
            spec: None,
            last_price: None,
            net_position: 0,
            available: Money::ZERO,
            day_pnl: Money::ZERO,
            now,
        }
    }
}
