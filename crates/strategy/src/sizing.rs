//! 仓位 sizing：风险预算与波动率目标。
//!
//! 两个纯函数 + Rhai 注册（见 `script.rs`），给脚本/native 策略统一的头寸计算口径。
//! 所有价格都是实际小数价格，`multiplier` 是合约乘数（元/最小价差单位由调用方折算）。

/// 风险预算手数：单笔风险占权益的比例换算成手数。
///
/// 每手最大亏损 = `|entry - stop| × multiplier`，手数 = `equity × risk_pct ÷ 每手亏损`。
/// 拿不到止损位（价格相等）或参数非法时返回 0 —— 算不出风险就不开仓。
pub fn risk_lots(equity: f64, risk_pct: f64, entry: f64, stop: f64, multiplier: f64) -> i64 {
    let per_lot_loss = (entry - stop).abs() * multiplier;
    if equity <= 0.0 || risk_pct <= 0.0 || multiplier <= 0.0 || per_lot_loss <= 0.0 {
        return 0;
    }
    let budget = equity * risk_pct;
    (budget / per_lot_loss).floor() as i64
}

/// 波动率目标手数：按目标年化波动与已实现年化波动之比缩放名义敞口。
///
/// `lots = equity × (target_vol / realized_vol) ÷ (price × multiplier)`，
/// 上限 `max_lots`（≤ 0 表示不封顶）。波动用小数口径（0.2 = 20% 年化）。
/// 已实现波动为 0（无数据/横盘）时返回 0，避免在波动率失效时给出满仓。
pub fn vol_target_lots(
    equity: f64,
    target_vol: f64,
    realized_vol: f64,
    price: f64,
    multiplier: f64,
    max_lots: i64,
) -> i64 {
    if equity <= 0.0
        || target_vol <= 0.0
        || realized_vol <= 0.0
        || price <= 0.0
        || multiplier <= 0.0
    {
        return 0;
    }
    let notional = equity * (target_vol / realized_vol);
    let per_lot = price * multiplier;
    let lots = (notional / per_lot).floor() as i64;
    if lots <= 0 {
        return 0;
    }
    if max_lots > 0 {
        lots.min(max_lots)
    } else {
        lots
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn risk_lots_scales_with_budget_and_stop_distance() {
        // 权益 100 万，单笔风险 1% = 1 万元；止损距离 20 元 × 乘数 10 → 每手亏 200 元。
        assert_eq!(risk_lots(1_000_000.0, 0.01, 3000.0, 2980.0, 10.0), 50);
        // 止损距离减半 → 手数翻倍。
        assert_eq!(risk_lots(1_000_000.0, 0.01, 3000.0, 2990.0, 10.0), 100);
        // 风险比例加大 → 手数放大。
        assert_eq!(risk_lots(1_000_000.0, 0.02, 3000.0, 2980.0, 10.0), 100);
    }

    #[test]
    fn risk_lots_never_returns_fraction_or_negative() {
        // 62.5 / 50 = 1.25 → 向下取整 1 手。
        assert_eq!(risk_lots(1_250.0, 0.05, 100.0, 95.0, 10.0), 1);
        assert_eq!(risk_lots(0.0, 0.01, 100.0, 90.0, 10.0), 0);
        assert_eq!(risk_lots(1_000.0, 0.0, 100.0, 90.0, 10.0), 0);
        assert_eq!(risk_lots(1_000.0, -0.1, 100.0, 90.0, 10.0), 0);
        assert_eq!(risk_lots(1_000.0, 0.01, 100.0, 90.0, 0.0), 0);
    }

    #[test]
    fn risk_lots_zero_distance_means_no_stop() {
        // 没有止损位（entry == stop）：算不出风险，直接不开仓。
        assert_eq!(risk_lots(1_000_000.0, 0.01, 3000.0, 3000.0, 10.0), 0);
    }

    #[test]
    fn vol_target_lots_scales_with_vol_ratio() {
        // 目标 20% / 已实现 10% = 2 倍杠杆 → 名义 200 万；每手 5000 元 → 400 手。
        assert_eq!(
            vol_target_lots(1_000_000.0, 0.20, 0.10, 1000.0, 5.0, 0),
            400
        );
        // 目标减半 → 手数减半。
        assert_eq!(
            vol_target_lots(1_000_000.0, 0.10, 0.10, 1000.0, 5.0, 0),
            200
        );
    }

    #[test]
    fn vol_target_lots_caps_and_floors() {
        // 封顶生效。
        assert_eq!(
            vol_target_lots(1_000_000.0, 0.20, 0.10, 1000.0, 5.0, 50),
            50
        );
        // 名义不足一手 → 0。
        assert_eq!(vol_target_lots(1_000.0, 0.20, 0.10, 1000.0, 5.0, 0), 0);
        // 已实现波动为 0 → 拒绝给满仓。
        assert_eq!(vol_target_lots(1_000_000.0, 0.20, 0.0, 1000.0, 5.0, 0), 0);
        assert_eq!(vol_target_lots(1_000_000.0, 0.0, 0.10, 1000.0, 5.0, 0), 0);
        assert_eq!(vol_target_lots(1_000_000.0, 0.20, 0.10, 0.0, 5.0, 0), 0);
    }
}
