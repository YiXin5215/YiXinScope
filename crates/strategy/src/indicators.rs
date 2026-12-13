//! 指标库：Rust 侧实现，注册给 Rhai 调用（避免脚本里写循环拖慢引擎）。

/// 简单移动平均。
pub fn sma(values: &[f64], period: usize) -> Option<f64> {
    if period == 0 || values.len() < period {
        return None;
    }
    let sum: f64 = values[values.len() - period..].iter().sum();
    Some(sum / period as f64)
}

/// 指数移动平均：首值用前 `period` 个的 SMA 作为种子。
pub fn ema(values: &[f64], period: usize) -> Option<f64> {
    if period == 0 || values.len() < period {
        return None;
    }
    let seed = sma(&values[..period], period)?;
    let alpha = 2.0 / (period as f64 + 1.0);
    let mut e = seed;
    for &v in &values[period..] {
        e = alpha * v + (1.0 - alpha) * e;
    }
    Some(e)
}

/// 平均真实波幅（Wilder 平滑）。
pub fn atr(highs: &[f64], lows: &[f64], closes: &[f64], period: usize) -> Option<f64> {
    let n = highs.len().min(lows.len()).min(closes.len());
    if period == 0 || n < period + 1 {
        return None;
    }
    let highs = &highs[n - period - 1..];
    let lows = &lows[n - period - 1..];
    let closes = &closes[n - period - 1..];
    let mut trs = Vec::with_capacity(period);
    for i in 1..=period {
        let prev_close = closes[i - 1];
        let tr = (highs[i] - lows[i])
            .max((highs[i] - prev_close).abs())
            .max((lows[i] - prev_close).abs());
        trs.push(tr);
    }
    let mut value = trs.iter().sum::<f64>() / period as f64;
    // 用剩余数据做 Wilder 递推
    for i in period + 1..highs.len() {
        let prev_close = closes[i - 1];
        let tr = (highs[i] - lows[i])
            .max((highs[i] - prev_close).abs())
            .max((lows[i] - prev_close).abs());
        value = (value * (period as f64 - 1.0) + tr) / period as f64;
    }
    Some(value)
}

/// RSI（Wilder）。
pub fn rsi(closes: &[f64], period: usize) -> Option<f64> {
    if period == 0 || closes.len() < period + 1 {
        return None;
    }
    let start = closes.len() - period - 1;
    let mut gain = 0.0;
    let mut loss = 0.0;
    for i in start + 1..closes.len() {
        let diff = closes[i] - closes[i - 1];
        if diff >= 0.0 {
            gain += diff;
        } else {
            loss -= diff;
        }
    }
    let avg_gain = gain / period as f64;
    let avg_loss = loss / period as f64;
    if avg_loss == 0.0 {
        return Some(100.0);
    }
    let rs = avg_gain / avg_loss;
    Some(100.0 - 100.0 / (1.0 + rs))
}

/// 布林带：返回 (中轨, 上轨, 下轨)。
pub fn boll(values: &[f64], period: usize, k: f64) -> Option<(f64, f64, f64)> {
    let mid = sma(values, period)?;
    let slice = &values[values.len() - period..];
    let var = slice.iter().map(|v| (v - mid).powi(2)).sum::<f64>() / period as f64;
    let sd = var.sqrt();
    Some((mid, mid + k * sd, mid - k * sd))
}

/// 区间最高价。
pub fn highest(values: &[f64], period: usize) -> Option<f64> {
    if period == 0 || values.len() < period {
        return None;
    }
    values[values.len() - period..]
        .iter()
        .copied()
        .fold(None, |acc: Option<f64>, v| {
            Some(acc.map_or(v, |a| a.max(v)))
        })
}

/// 区间最低价。
pub fn lowest(values: &[f64], period: usize) -> Option<f64> {
    if period == 0 || values.len() < period {
        return None;
    }
    values[values.len() - period..]
        .iter()
        .copied()
        .fold(None, |acc: Option<f64>, v| {
            Some(acc.map_or(v, |a| a.min(v)))
        })
}

/// 加权移动平均：越近的样本权重越大（1..=period）。
pub fn wma(values: &[f64], period: usize) -> Option<f64> {
    if period == 0 || values.len() < period {
        return None;
    }
    let slice = &values[values.len() - period..];
    let mut weighted = 0.0;
    let mut weight_sum = 0.0;
    for (i, v) in slice.iter().enumerate() {
        let w = (i + 1) as f64;
        weighted += w * v;
        weight_sum += w;
    }
    Some(weighted / weight_sum)
}

/// 总体标准差。
pub fn stddev(values: &[f64], period: usize) -> Option<f64> {
    let mean = sma(values, period)?;
    let slice = &values[values.len() - period..];
    let var = slice.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / period as f64;
    Some(var.sqrt())
}

/// 变动率（百分比）：`(最新值 / period 前值 - 1) * 100`。
pub fn roc(values: &[f64], period: usize) -> Option<f64> {
    if period == 0 || values.len() < period + 1 {
        return None;
    }
    let last = *values.last()?;
    let base = values[values.len() - 1 - period];
    if base == 0.0 {
        return None;
    }
    Some((last / base - 1.0) * 100.0)
}

/// EMA 序列（与输入尾部对齐），用于 MACD 等多段计算。
/// 返回长度 = `n - period + 1`，首元素对应输入下标 `period - 1`。
pub fn ema_series(values: &[f64], period: usize) -> Vec<f64> {
    if period == 0 || values.len() < period {
        return Vec::new();
    }
    let seed = values[..period].iter().sum::<f64>() / period as f64;
    let alpha = 2.0 / (period as f64 + 1.0);
    let mut out = Vec::with_capacity(values.len() - period + 1);
    let mut e = seed;
    out.push(e);
    for &v in &values[period..] {
        e = alpha * v + (1.0 - alpha) * e;
        out.push(e);
    }
    out
}

/// MACD：返回 (DIF, DEA, MACD 柱)。
pub fn macd(values: &[f64], fast: usize, slow: usize, signal: usize) -> Option<(f64, f64, f64)> {
    if fast == 0 || slow == 0 || signal == 0 || fast >= slow {
        return None;
    }
    let fast_series = ema_series(values, fast);
    let slow_series = ema_series(values, slow);
    if slow_series.is_empty() {
        return None;
    }
    let n = fast_series.len().min(slow_series.len());
    let dif: Vec<f64> = (0..n)
        .map(|i| fast_series[fast_series.len() - n + i] - slow_series[slow_series.len() - n + i])
        .collect();
    let dea_series = ema_series(&dif, signal);
    let dif_last = *dif.last()?;
    let dea_last = *dea_series.last()?;
    Some((dif_last, dea_last, 2.0 * (dif_last - dea_last)))
}

/// KDJ：返回 (K, D, J)。
pub fn kdj(
    highs: &[f64],
    lows: &[f64],
    closes: &[f64],
    period: usize,
    k_smooth: usize,
    d_smooth: usize,
) -> Option<(f64, f64, f64)> {
    let n = highs.len().min(lows.len()).min(closes.len());
    if period == 0 || n < period {
        return None;
    }
    let k_alpha = 1.0 / k_smooth.max(1) as f64;
    let d_alpha = 1.0 / d_smooth.max(1) as f64;
    let mut k = 50.0;
    let mut d = 50.0;
    for i in period - 1..n {
        let hh = highs[i + 1 - period..=i]
            .iter()
            .copied()
            .fold(f64::MIN, f64::max);
        let ll = lows[i + 1 - period..=i]
            .iter()
            .copied()
            .fold(f64::MAX, f64::min);
        let rsv = if hh > ll {
            (closes[i] - ll) / (hh - ll) * 100.0
        } else {
            50.0
        };
        k = (1.0 - k_alpha) * k + k_alpha * rsv;
        d = (1.0 - d_alpha) * d + d_alpha * k;
    }
    Some((k, d, 3.0 * k - 2.0 * d))
}

/// CCI：顺势指标。
pub fn cci(highs: &[f64], lows: &[f64], closes: &[f64], period: usize) -> Option<f64> {
    let n = highs.len().min(lows.len()).min(closes.len());
    if period == 0 || n < period {
        return None;
    }
    let tp: Vec<f64> = (0..n)
        .map(|i| (highs[i] + lows[i] + closes[i]) / 3.0)
        .collect();
    let window = &tp[n - period..];
    let mean = window.iter().sum::<f64>() / period as f64;
    let mean_dev = window.iter().map(|v| (v - mean).abs()).sum::<f64>() / period as f64;
    if mean_dev == 0.0 {
        return Some(0.0);
    }
    Some((tp[n - 1] - mean) / (0.015 * mean_dev))
}

/// VWAP：按典型价与成交量加权的均价。
pub fn vwap(
    highs: &[f64],
    lows: &[f64],
    closes: &[f64],
    volumes: &[f64],
    period: usize,
) -> Option<f64> {
    let n = highs
        .len()
        .min(lows.len())
        .min(closes.len())
        .min(volumes.len());
    if period == 0 || n < period {
        return None;
    }
    let start = n - period;
    let mut price_volume = 0.0;
    let mut volume_sum = 0.0;
    for i in start..n {
        let typical = (highs[i] + lows[i] + closes[i]) / 3.0;
        price_volume += typical * volumes[i];
        volume_sum += volumes[i];
    }
    if volume_sum <= 0.0 {
        return None;
    }
    Some(price_volume / volume_sum)
}

/// 唐奇安通道：返回 (区间最高, 区间最低)。
pub fn donchian(highs: &[f64], lows: &[f64], period: usize) -> Option<(f64, f64)> {
    let n = highs.len().min(lows.len());
    if period == 0 || n < period {
        return None;
    }
    Some((highest(highs, period)?, lowest(lows, period)?))
}

/// ATR 序列（Wilder 平滑），配合止损单做 ATR 倍数止损。
///
/// 返回长度 = `n - period`（n 为三列的最短长度），第 j 个元素对应输入下标
/// `period + j`：首个 ATR 是前 `period` 个 TR 的均值，之后按 Wilder 递推。
pub fn atr_series(highs: &[f64], lows: &[f64], closes: &[f64], period: usize) -> Vec<f64> {
    let n = highs.len().min(lows.len()).min(closes.len());
    if period == 0 || n < period + 1 {
        return Vec::new();
    }
    let tr = |i: usize| -> f64 {
        (highs[i] - lows[i])
            .max((highs[i] - closes[i - 1]).abs())
            .max((lows[i] - closes[i - 1]).abs())
    };
    let p = period as f64;
    let mut value: f64 = (1..=period).map(tr).sum::<f64>() / p;
    let mut out = Vec::with_capacity(n - period);
    out.push(value);
    for i in period + 1..n {
        value = (value * (p - 1.0) + tr(i)) / p;
        out.push(value);
    }
    out
}

/// ADX 趋势强度（Wilder 口径）：返回 (ADX, +DI, -DI)。
///
/// 需要至少 `2 * period + 1` 根数据；DI/ADX 均按 Wilder 平滑。
pub fn adx(highs: &[f64], lows: &[f64], closes: &[f64], period: usize) -> Option<(f64, f64, f64)> {
    let n = highs.len().min(lows.len()).min(closes.len());
    if period == 0 || n < 2 * period + 1 {
        return None;
    }
    let tr = |i: usize| -> f64 {
        (highs[i] - lows[i])
            .max((highs[i] - closes[i - 1]).abs())
            .max((lows[i] - closes[i - 1]).abs())
    };
    let dm = |i: usize| -> (f64, f64) {
        let up = highs[i] - highs[i - 1];
        let down = lows[i - 1] - lows[i];
        let plus = if up > down && up > 0.0 { up } else { 0.0 };
        let minus = if down > up && down > 0.0 { down } else { 0.0 };
        (plus, minus)
    };
    let p = period as f64;
    let dx_of = |tr_s: f64, pdm_s: f64, mdm_s: f64| -> (f64, f64, f64) {
        if tr_s <= 0.0 {
            return (0.0, 0.0, 0.0);
        }
        let pdi = 100.0 * pdm_s / tr_s;
        let mdi = 100.0 * mdm_s / tr_s;
        let dx = if pdi + mdi <= 0.0 {
            0.0
        } else {
            100.0 * (pdi - mdi).abs() / (pdi + mdi)
        };
        (dx, pdi, mdi)
    };
    // Wilder 初始平滑：前 period 个 TR/DM 直接求和。
    let mut tr_s = 0.0;
    let mut pdm_s = 0.0;
    let mut mdm_s = 0.0;
    for i in 1..=period {
        tr_s += tr(i);
        let (plus, minus) = dm(i);
        pdm_s += plus;
        mdm_s += minus;
    }
    // 逐根递推，收集每个周期末的 DX。
    let mut dxs = Vec::new();
    let (dx, _, _) = dx_of(tr_s, pdm_s, mdm_s);
    dxs.push(dx);
    for i in period + 1..n {
        tr_s = tr_s - tr_s / p + tr(i);
        let (plus, minus) = dm(i);
        pdm_s = pdm_s - pdm_s / p + plus;
        mdm_s = mdm_s - mdm_s / p + minus;
        let (dx, _, _) = dx_of(tr_s, pdm_s, mdm_s);
        dxs.push(dx);
    }
    // ADX：DX 的 Wilder 平滑（首值为前 period 个 DX 的均值）。
    let mut adx_v = dxs[..period].iter().sum::<f64>() / p;
    for &dx in &dxs[period..] {
        adx_v = (adx_v * (p - 1.0) + dx) / p;
    }
    let (_, pdi, mdi) = dx_of(tr_s, pdm_s, mdm_s);
    Some((adx_v, pdi, mdi))
}

/// 经典随机指标 %K/%D（SMA 平滑，区别于 KDJ 的加权平滑）：返回 (K, D)。
pub fn stoch(
    highs: &[f64],
    lows: &[f64],
    closes: &[f64],
    period: usize,
    k_smooth: usize,
    d_smooth: usize,
) -> Option<(f64, f64)> {
    let n = highs.len().min(lows.len()).min(closes.len());
    if period == 0 || k_smooth == 0 || d_smooth == 0 || n < period {
        return None;
    }
    // 原始 RSV：收盘价在周期高低价带内的位置。
    let mut raw = Vec::with_capacity(n - period + 1);
    for i in period - 1..n {
        let hh = highs[i + 1 - period..=i]
            .iter()
            .copied()
            .fold(f64::MIN, f64::max);
        let ll = lows[i + 1 - period..=i]
            .iter()
            .copied()
            .fold(f64::MAX, f64::min);
        raw.push(if hh > ll {
            (closes[i] - ll) / (hh - ll) * 100.0
        } else {
            50.0
        });
    }
    // %K = RSV 的 SMA，%D = %K 的 SMA。
    let k_series: Vec<f64> = (k_smooth - 1..raw.len())
        .map(|i| raw[i + 1 - k_smooth..=i].iter().sum::<f64>() / k_smooth as f64)
        .collect();
    let k = *k_series.last()?;
    let d = sma(&k_series, d_smooth)?;
    Some((k, d))
}

/// 威廉指标 %R：收盘价在周期高低价带内的相对位置，取值 (0, -100]。
pub fn willr(highs: &[f64], lows: &[f64], closes: &[f64], period: usize) -> Option<f64> {
    let n = highs.len().min(lows.len()).min(closes.len());
    if period == 0 || n < period {
        return None;
    }
    let hh = highest(highs, period)?;
    let ll = lowest(lows, period)?;
    let c = closes[n - 1];
    if hh == ll {
        return Some(-50.0);
    }
    Some(-100.0 * (hh - c) / (hh - ll))
}

/// OBV 能量潮：收盘上涨加量、下跌减量、持平不动，返回窗口累计值。
///
/// `closes`/`volumes` 按尾部对齐（取两者较短长度）。
pub fn obv(closes: &[f64], volumes: &[f64]) -> Option<f64> {
    let n = closes.len().min(volumes.len());
    if n < 2 {
        return None;
    }
    let base = closes.len() - n;
    let vol_base = volumes.len() - n;
    let mut o = 0.0;
    for i in 1..n {
        let (c, c_prev) = (closes[base + i], closes[base + i - 1]);
        let v = volumes[vol_base + i];
        if c > c_prev {
            o += v;
        } else if c < c_prev {
            o -= v;
        }
    }
    Some(o)
}

/// 动量（绝对值）：最新值减去 `period` 根之前的值（与 ROC 相对，ROC 是百分比）。
pub fn mom(values: &[f64], period: usize) -> Option<f64> {
    if period == 0 || values.len() < period + 1 {
        return None;
    }
    Some(values[values.len() - 1] - values[values.len() - 1 - period])
}

/// Pearson 相关系数（尾部窗口对齐，窗口 = `period`），用于跨品种联动分析。
pub fn corr(a: &[f64], b: &[f64], period: usize) -> Option<f64> {
    let n = a.len().min(b.len());
    if period < 2 || n < period {
        return None;
    }
    let x = &a[a.len() - period..];
    let y = &b[b.len() - period..];
    let mx = x.iter().sum::<f64>() / period as f64;
    let my = y.iter().sum::<f64>() / period as f64;
    let mut cov = 0.0;
    let mut var_x = 0.0;
    let mut var_y = 0.0;
    for i in 0..period {
        let dx = x[i] - mx;
        let dy = y[i] - my;
        cov += dx * dy;
        var_x += dx * dx;
        var_y += dy * dy;
    }
    let denom = (var_x * var_y).sqrt();
    if denom <= 0.0 {
        return Some(0.0);
    }
    Some(cov / denom)
}

/// CAPM β（尾部窗口）：`cov(A, B) / var(B)`，B 为基准序列（如指数）。
pub fn beta(a: &[f64], b: &[f64], period: usize) -> Option<f64> {
    let n = a.len().min(b.len());
    if period < 2 || n < period {
        return None;
    }
    let x = &a[a.len() - period..];
    let y = &b[b.len() - period..];
    let mx = x.iter().sum::<f64>() / period as f64;
    let my = y.iter().sum::<f64>() / period as f64;
    let mut cov = 0.0;
    let mut var_y = 0.0;
    for i in 0..period {
        let dx = x[i] - mx;
        let dy = y[i] - my;
        cov += dx * dy;
        var_y += dy * dy;
    }
    if var_y <= 0.0 {
        return None;
    }
    Some(cov / var_y)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sma_basic() {
        assert_eq!(sma(&[1.0, 2.0, 3.0, 4.0], 2), Some(3.5));
        assert_eq!(sma(&[1.0], 2), None);
    }

    #[test]
    fn ema_seeded_by_sma() {
        let v = [1.0, 2.0, 3.0, 4.0, 5.0];
        // 前 3 个均值 2.0，alpha=0.5 → 0.5*4+0.5*2=3.0 → 0.5*5+0.5*3=4.0
        assert!((ema(&v, 3).unwrap() - 4.0).abs() < 1e-12);
    }

    #[test]
    fn rsi_extremes() {
        let up: Vec<f64> = (0..20).map(|i| 100.0 + i as f64).collect();
        assert_eq!(rsi(&up, 14), Some(100.0));
        let down: Vec<f64> = (0..20).map(|i| 100.0 - i as f64).collect();
        assert!(rsi(&down, 14).unwrap() < 1e-9);
    }

    #[test]
    fn atr_positive() {
        let highs = [10.0, 11.0, 12.0, 13.0, 14.0];
        let lows = [9.0, 10.0, 11.0, 12.0, 13.0];
        let closes = [9.5, 10.5, 11.5, 12.5, 13.5];
        let a = atr(&highs, &lows, &closes, 3).unwrap();
        assert!(a > 0.0 && a < 5.0);
    }

    #[test]
    fn boll_symmetric() {
        let v = [1.0, 2.0, 3.0, 2.0, 1.0];
        let (mid, up, low) = boll(&v, 5, 2.0).unwrap();
        assert!((mid - 1.8).abs() < 1e-12);
        assert!((up - mid).abs() - (mid - low).abs() < 1e-12);
    }

    #[test]
    fn highest_lowest() {
        let v = [3.0, 1.0, 4.0, 1.0, 5.0];
        assert_eq!(highest(&v, 3), Some(5.0));
        assert_eq!(lowest(&v, 3), Some(1.0));
        assert_eq!(highest(&v, 9), None);
    }

    #[test]
    fn wma_weights_recent_more() {
        // 权重 1,2,3：(1*1 + 2*2 + 3*3)/6 = 14/6
        let v = [1.0, 2.0, 3.0];
        assert!((wma(&v, 3).unwrap() - 14.0 / 6.0).abs() < 1e-12);
        assert!(wma(&v, 3).unwrap() > sma(&v, 3).unwrap());
    }

    #[test]
    fn stddev_constant_is_zero() {
        assert_eq!(stddev(&[5.0, 5.0, 5.0], 3), Some(0.0));
        assert!((stddev(&[1.0, 2.0, 3.0], 3).unwrap() - (2.0f64 / 3.0).sqrt()).abs() < 1e-12);
    }

    #[test]
    fn roc_basic() {
        assert!((roc(&[100.0, 110.0], 1).unwrap() - 10.0).abs() < 1e-9);
        assert_eq!(roc(&[100.0], 1), None);
    }

    #[test]
    fn macd_converges_on_constant_series() {
        let v = vec![10.0; 60];
        let (dif, dea, hist) = macd(&v, 12, 26, 9).unwrap();
        assert!(dif.abs() < 1e-9);
        assert!(dea.abs() < 1e-9);
        assert!(hist.abs() < 1e-9);
    }

    #[test]
    fn kdj_bounds_and_shape() {
        let highs = [10.0, 11.0, 12.0, 13.0, 14.0, 15.0];
        let lows = [9.0, 10.0, 11.0, 12.0, 13.0, 14.0];
        let closes = [9.5, 10.5, 11.5, 12.5, 13.5, 14.5];
        let (k, d, j) = kdj(&highs, &lows, &closes, 3, 3, 3).unwrap();
        assert!(k > 50.0 && k <= 100.0);
        assert!(d > 50.0 && d <= 100.0);
        assert!((j - (3.0 * k - 2.0 * d)).abs() < 1e-12);
    }

    #[test]
    fn cci_flat_window_is_zero() {
        let v = [10.0; 10];
        assert_eq!(cci(&v, &v, &v, 5), Some(0.0));
    }

    #[test]
    fn vwap_uses_volume_weights() {
        let highs = [10.0, 20.0];
        let lows = [10.0, 20.0];
        let closes = [10.0, 20.0];
        let volumes = [1.0, 3.0];
        assert!((vwap(&highs, &lows, &closes, &volumes, 2).unwrap() - 17.5).abs() < 1e-12);
        assert_eq!(vwap(&highs, &lows, &closes, &[0.0, 0.0], 2), None);
    }

    #[test]
    fn donchian_channel() {
        let highs = [3.0, 5.0, 4.0];
        let lows = [1.0, 2.0, 0.0];
        assert_eq!(donchian(&highs, &lows, 3), Some((5.0, 0.0)));
        assert_eq!(donchian(&highs, &lows, 4), None);
    }

    #[test]
    fn atr_series_matches_atr_on_same_tail() {
        let highs: Vec<f64> = (0..30).map(|i| 10.0 + i as f64 * 0.3).collect();
        let lows: Vec<f64> = (0..30).map(|i| 9.0 + i as f64 * 0.3).collect();
        let closes: Vec<f64> = (0..30).map(|i| 9.5 + i as f64 * 0.3).collect();
        let series = atr_series(&highs, &lows, &closes, 14);
        assert_eq!(series.len(), 30 - 14);
        // 递推口径与已有的 atr() 末值一致。
        let last = series.last().unwrap();
        let a = atr(&highs, &lows, &closes, 14).unwrap();
        assert!((last - a).abs() < 1e-9, "series={last} atr={a}");
        assert_eq!(atr_series(&highs, &lows, &closes, 0), Vec::<f64>::new());
    }

    #[test]
    fn adx_detects_trend_and_returns_di_sign() {
        // 单边上行：+DI 应大于 -DI，ADX 随趋势强化而升高。
        let n = 60;
        let highs: Vec<f64> = (0..n).map(|i| 100.0 + i as f64 + 1.0).collect();
        let lows: Vec<f64> = (0..n).map(|i| 100.0 + i as f64 - 1.0).collect();
        let closes: Vec<f64> = (0..n).map(|i| 100.0 + i as f64).collect();
        let (a, pdi, mdi) = adx(&highs, &lows, &closes, 14).unwrap();
        assert!(a > 25.0, "强趋势 ADX 应显著大于 25，实际 {a}");
        assert!(pdi > mdi, "上行趋势 +DI 应大于 -DI：{pdi} vs {mdi}");
        assert!(adx(&highs, &lows, &closes, 0).is_none());
        assert!(adx(&highs, &lows, &closes, 31).is_none(), "数据不足 2p+1");
    }

    #[test]
    fn stoch_bounds_and_sma_semantics() {
        // D 需要 k_series ≥ d_smooth，因此数据长度至少 period + k + d - 2。
        let highs = [10.0, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0, 17.0];
        let lows = [9.0, 10.0, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0];
        let closes = [9.5, 10.5, 11.5, 12.5, 13.5, 14.5, 15.5, 16.5];
        let (k, d) = stoch(&highs, &lows, &closes, 3, 3, 3).unwrap();
        assert!((50.0..=100.0).contains(&k), "连续上行 K 应靠近 100：{k}");
        assert!(d <= k, "SMA 平滑的 D 不应超过 K：{d} vs {k}");
        assert!(stoch(&highs, &lows, &closes, 0, 3, 3).is_none());
        assert!(
            stoch(&highs, &lows, &closes, 3, 3, 9).is_none(),
            "D 平滑窗口不足"
        );
    }

    #[test]
    fn willr_position_in_range() {
        let highs = [10.0, 11.0, 12.0, 13.0, 14.0];
        let lows = [9.0, 10.0, 11.0, 12.0, 13.0];
        let closes = [9.5, 10.5, 11.5, 12.5, 13.8];
        let r = willr(&highs, &lows, &closes, 5).unwrap();
        assert!((-100.0..=0.0).contains(&r), "%R 取值范围 (0,-100]：{r}");
        // 收盘接近区间最高 → %R 接近 0。
        assert!(r > -20.0);
        assert_eq!(willr(&highs, &lows, &closes, 6), None);
    }

    #[test]
    fn obv_accumulates_signed_volume() {
        let closes = [10.0, 11.0, 10.5, 11.0];
        let volumes = [1.0, 2.0, 3.0, 4.0];
        // +2 -3 +4 = 3
        assert!((obv(&closes, &volumes).unwrap() - 3.0).abs() < 1e-12);
        assert_eq!(obv(&[1.0], &[1.0]), None);
    }

    #[test]
    fn mom_absolute_difference() {
        assert!((mom(&[100.0, 105.0, 110.0], 2).unwrap() - 10.0).abs() < 1e-12);
        assert_eq!(mom(&[100.0], 1), None);
        assert_eq!(mom(&[1.0, 2.0], 0), None);
    }

    #[test]
    fn corr_perfect_and_anticorrelated() {
        let a: Vec<f64> = (0..10).map(|i| i as f64).collect();
        let b: Vec<f64> = (0..10).map(|i| i as f64 * 2.0).collect();
        assert!((corr(&a, &b, 10).unwrap() - 1.0).abs() < 1e-12);
        // 完全反向 → -1。
        let neg: Vec<f64> = (0..10).map(|i| 9.0 - i as f64).collect();
        assert!((corr(&a, &neg, 10).unwrap() + 1.0).abs() < 1e-12);
        assert_eq!(corr(&a, &b, 1), None);
    }

    #[test]
    fn beta_matches_cov_over_variance() {
        // B 是 A 的两倍 → cov(a,2a)/var(2a) = 2*var(a)/(4*var(a)) = 0.5。
        let a: Vec<f64> = (0..10).map(|i| i as f64).collect();
        let b: Vec<f64> = a.iter().map(|v| v * 2.0).collect();
        assert!((beta(&a, &b, 10).unwrap() - 0.5).abs() < 1e-12);
        // 基准恒定（方差 0）→ None。
        let flat = vec![5.0; 10];
        assert_eq!(beta(&a, &flat, 10), None);
    }
}
