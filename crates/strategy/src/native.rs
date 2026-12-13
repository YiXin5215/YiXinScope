//! 原生策略：双均线交叉（用于验证引擎与作为模板）。

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use yixin_core::{Bar, InstrumentId, OrderType};

use crate::ctx::StrategyCtx;
use crate::indicators;
use crate::{Result, Strategy, StrategyError};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SmaCrossParams {
    pub instrument: String,
    pub fast: usize,
    pub slow: usize,
    pub lots: i64,
}

impl Default for SmaCrossParams {
    fn default() -> Self {
        SmaCrossParams {
            instrument: "SHFE.rb".to_string(),
            fast: 5,
            slow: 20,
            lots: 1,
        }
    }
}

pub struct SmaCrossStrategy {
    instrument: InstrumentId,
    fast: usize,
    slow: usize,
    lots: i64,
    name: String,
    /// 最近一根 bar 的指标与信号（实例面板变量展示，不参与调参）。
    last_fast: Option<f64>,
    last_slow: Option<f64>,
    last_signal: &'static str,
}

impl SmaCrossStrategy {
    pub fn new(params: SmaCrossParams) -> Result<Self> {
        if params.fast == 0 || params.slow <= params.fast {
            return Err(StrategyError::InvalidParam(
                "必须满足 0 < fast < slow".into(),
            ));
        }
        if params.lots <= 0 {
            return Err(StrategyError::InvalidParam("lots 必须大于 0".into()));
        }
        let instrument = params
            .instrument
            .parse()
            .map_err(|e| StrategyError::InvalidParam(format!("合约非法: {e}")))?;
        Ok(SmaCrossStrategy {
            instrument,
            fast: params.fast,
            slow: params.slow,
            lots: params.lots,
            name: format!("SMA({}/{})", params.fast, params.slow),
            last_fast: None,
            last_slow: None,
            last_signal: "预热",
        })
    }
}

impl Strategy for SmaCrossStrategy {
    fn name(&self) -> &str {
        &self.name
    }

    fn on_init(&mut self, ctx: &mut StrategyCtx) -> Result<()> {
        ctx.subscribe(self.instrument.clone());
        ctx.log(format!(
            "{} 初始化：{} fast={} slow={} lots={}",
            self.name, self.instrument, self.fast, self.slow, self.lots
        ));
        Ok(())
    }

    fn on_bar(&mut self, ctx: &mut StrategyCtx, _bar: &Bar) -> Result<()> {
        let closes = ctx.close_series(&self.instrument, self.slow + 1);
        if closes.len() < self.slow + 1 {
            return Ok(());
        }
        let prev = &closes[..closes.len() - 1];
        let (Some(fast_now), Some(fast_prev), Some(slow_now), Some(slow_prev)) = (
            indicators::sma(&closes, self.fast),
            indicators::sma(prev, self.fast),
            indicators::sma(&closes, self.slow),
            indicators::sma(prev, self.slow),
        ) else {
            return Ok(());
        };

        let pos = ctx.position(&self.instrument);
        let golden = fast_prev <= slow_prev && fast_now > slow_now;
        let death = fast_prev >= slow_prev && fast_now < slow_now;

        self.last_fast = Some(fast_now);
        self.last_slow = Some(slow_now);
        self.last_signal = if golden {
            "金叉"
        } else if death {
            "死叉"
        } else {
            "无"
        };

        if golden && pos.net() == 0 {
            ctx.log(format!(
                "{} 金叉 fast={fast_now:.2} slow={slow_now:.2}，市价开多 {} 手",
                self.name, self.lots
            ));
            ctx.buy(&self.instrument, self.lots, OrderType::Market, None);
        } else if death && pos.long > 0 {
            ctx.log(format!(
                "{} 死叉 fast={fast_now:.2} slow={slow_now:.2}，平多 {} 手",
                self.name, pos.long
            ));
            ctx.close_long(&self.instrument, pos.long, OrderType::Market, None);
        }
        Ok(())
    }

    fn on_stop(&mut self, ctx: &mut StrategyCtx) -> Result<()> {
        ctx.log(format!("{} 停止，剩余订单将按收盘价处理", self.name));
        Ok(())
    }

    fn params(&self) -> HashMap<String, f64> {
        HashMap::from([
            ("fast".to_string(), self.fast as f64),
            ("slow".to_string(), self.slow as f64),
            ("lots".to_string(), self.lots as f64),
        ])
    }

    fn variables(&self) -> Vec<(String, String)> {
        vec![
            ("快线".to_string(), crate::fmt_opt(self.last_fast)),
            ("慢线".to_string(), crate::fmt_opt(self.last_slow)),
            ("信号".to_string(), self.last_signal.to_string()),
        ]
    }
}

/// 唐奇安通道突破参数。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BreakoutParams {
    pub instrument: String,
    /// 入场通道周期（突破 N 根最高价做多 / 最低价做空）。
    pub entry: usize,
    /// 离场通道周期。
    pub exit: usize,
    pub lots: i64,
}

impl Default for BreakoutParams {
    fn default() -> Self {
        BreakoutParams {
            instrument: "SHFE.rb".to_string(),
            entry: 20,
            exit: 10,
            lots: 1,
        }
    }
}

/// 唐奇安通道突破：收盘突破前 N 根高点做多，跌破前 M 根低点离场；空头对称。
pub struct BreakoutStrategy {
    instrument: InstrumentId,
    entry: usize,
    exit: usize,
    lots: i64,
    name: String,
    /// 最近一根 bar 的通道与信号（实例面板变量展示，不参与调参）。
    last_upper: Option<f64>,
    last_lower: Option<f64>,
    last_close: Option<f64>,
    last_signal: &'static str,
}

impl BreakoutStrategy {
    pub fn new(params: BreakoutParams) -> Result<Self> {
        if params.entry == 0 || params.exit == 0 {
            return Err(StrategyError::InvalidParam(
                "entry/exit 周期必须大于 0".into(),
            ));
        }
        if params.lots <= 0 {
            return Err(StrategyError::InvalidParam("lots 必须大于 0".into()));
        }
        let instrument = params
            .instrument
            .parse()
            .map_err(|e| StrategyError::InvalidParam(format!("合约非法: {e}")))?;
        Ok(BreakoutStrategy {
            instrument,
            entry: params.entry,
            exit: params.exit,
            lots: params.lots,
            name: format!("BREAKOUT({}/{})", params.entry, params.exit),
            last_upper: None,
            last_lower: None,
            last_close: None,
            last_signal: "预热",
        })
    }
}

impl Strategy for BreakoutStrategy {
    fn name(&self) -> &str {
        &self.name
    }

    fn on_init(&mut self, ctx: &mut StrategyCtx) -> Result<()> {
        ctx.subscribe(self.instrument.clone());
        ctx.log(format!(
            "{} 初始化：{} entry={} exit={} lots={}",
            self.name, self.instrument, self.entry, self.exit, self.lots
        ));
        Ok(())
    }

    fn on_bar(&mut self, ctx: &mut StrategyCtx, _bar: &Bar) -> Result<()> {
        let width = self.entry.max(self.exit) + 1;
        let highs = ctx.high_series(&self.instrument, width);
        let lows = ctx.low_series(&self.instrument, width);
        let closes = ctx.close_series(&self.instrument, width);
        if highs.len() < width || lows.len() < width || closes.len() < width {
            return Ok(());
        }
        // 用「不含当前 bar」的通道，避免用当根高低点判断突破（未来函数）。
        let upper = indicators::highest(&highs[..highs.len() - 1], self.entry);
        let lower = indicators::lowest(&lows[..lows.len() - 1], self.entry);
        let exit_low = indicators::lowest(&lows[..lows.len() - 1], self.exit);
        let exit_high = indicators::highest(&highs[..highs.len() - 1], self.exit);
        let (Some(upper), Some(lower), Some(exit_low), Some(exit_high)) =
            (upper, lower, exit_low, exit_high)
        else {
            return Ok(());
        };
        let close = *closes.last().unwrap();
        let pos = ctx.position(&self.instrument);

        self.last_upper = Some(upper);
        self.last_lower = Some(lower);
        self.last_close = Some(close);
        self.last_signal = if close > upper {
            "突破上轨"
        } else if close < lower {
            "跌破下轨"
        } else if pos.net() != 0 && close < exit_low {
            "触及离场"
        } else {
            "无"
        };

        if pos.net() == 0 {
            if close > upper {
                ctx.log(format!(
                    "{} 突破上轨 {upper:.2}（收盘 {close:.2}），开多 {} 手",
                    self.name, self.lots
                ));
                ctx.buy(&self.instrument, self.lots, OrderType::Market, None);
            } else if close < lower {
                ctx.log(format!(
                    "{} 跌破下轨 {lower:.2}（收盘 {close:.2}），开空 {} 手",
                    self.name, self.lots
                ));
                ctx.sell(&self.instrument, self.lots, OrderType::Market, None);
            }
            return Ok(());
        }
        if pos.long > 0 && close < exit_low {
            ctx.log(format!(
                "{} 跌破离场轨 {exit_low:.2}，平多 {} 手",
                self.name, pos.long
            ));
            ctx.close_long(&self.instrument, pos.long, OrderType::Market, None);
        } else if pos.short > 0 && close > exit_high {
            ctx.log(format!(
                "{} 突破离场轨 {exit_high:.2}，平空 {} 手",
                self.name, pos.short
            ));
            ctx.close_short(&self.instrument, pos.short, OrderType::Market, None);
        }
        Ok(())
    }

    fn on_stop(&mut self, ctx: &mut StrategyCtx) -> Result<()> {
        ctx.log(format!("{} 停止", self.name));
        Ok(())
    }

    fn params(&self) -> HashMap<String, f64> {
        HashMap::from([
            ("entry".to_string(), self.entry as f64),
            ("exit".to_string(), self.exit as f64),
            ("lots".to_string(), self.lots as f64),
        ])
    }

    fn variables(&self) -> Vec<(String, String)> {
        vec![
            ("上轨".to_string(), crate::fmt_opt(self.last_upper)),
            ("下轨".to_string(), crate::fmt_opt(self.last_lower)),
            ("收盘".to_string(), crate::fmt_opt(self.last_close)),
            ("信号".to_string(), self.last_signal.to_string()),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_invalid_params() {
        let p = SmaCrossParams {
            fast: 20,
            slow: 5,
            ..SmaCrossParams::default()
        };
        assert!(SmaCrossStrategy::new(p).is_err());

        let p = SmaCrossParams {
            lots: 0,
            ..SmaCrossParams::default()
        };
        assert!(SmaCrossStrategy::new(p).is_err());
    }

    #[test]
    fn builds_with_defaults() {
        let s = SmaCrossStrategy::new(SmaCrossParams::default()).unwrap();
        assert_eq!(s.name(), "SMA(5/20)");
        assert_eq!(s.params()["slow"], 20.0);
    }

    #[test]
    fn breakout_rejects_zero_period_and_lots() {
        let p = BreakoutParams {
            entry: 0,
            ..BreakoutParams::default()
        };
        assert!(BreakoutStrategy::new(p).is_err());
        let p = BreakoutParams {
            lots: 0,
            ..BreakoutParams::default()
        };
        assert!(BreakoutStrategy::new(p).is_err());
    }

    #[test]
    fn breakout_builds_with_defaults() {
        let s = BreakoutStrategy::new(BreakoutParams::default()).unwrap();
        assert_eq!(s.name(), "BREAKOUT(20/10)");
        assert_eq!(s.params()["entry"], 20.0);
        assert_eq!(s.params()["exit"], 10.0);
    }
}
