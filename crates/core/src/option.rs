//! 期权基础模型：看涨/看跌、行权价、合约代码解析与 Black-76 定价。
//!
//! 国内商品期权均为「期货期权」且欧式行权，标的为对应期货合约，
//! 因此定价统一用 Black-76（以标的期货价格代替现货 + 持有成本）。
//!
//! 期权合约的合约部分沿用 CTP 原生写法（交易所前缀由合约标识统一携带）：
//! - 上期所/能源中心：`rb2612C2750`、`cu2612P68000`
//! - 大商所：`m2612-C-3000`
//! - 郑商所：`SR612C6000`（3 位年月）
//!
//! 交易所与标的期货合约由代码本身推断，不额外保存。

use std::f64::consts::{FRAC_1_SQRT_2, PI};

use chrono::NaiveDate;
use serde::{Deserialize, Serialize};

use crate::instrument::InstrumentId;

/// 期权方向。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ts_rs::TS)]
#[serde(rename_all = "snake_case")]
pub enum OptionType {
    Call,
    Put,
}

impl OptionType {
    pub fn as_str(self) -> &'static str {
        match self {
            OptionType::Call => "call",
            OptionType::Put => "put",
        }
    }

    /// CTP `TThostFtdcOptionsTypeType`：`'1'` 看涨、`'2'` 看跌。
    pub fn from_ctp(value: i8) -> Option<Self> {
        match value {
            49 => Some(OptionType::Call), // '1'
            50 => Some(OptionType::Put),  // '2'
            _ => None,
        }
    }
}

/// 期权合约的静态属性（随 [`InstrumentSpec`](crate::InstrumentSpec) 保存）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ts_rs::TS)]
pub struct OptionSpec {
    pub option_type: OptionType,
    /// 行权价（元）。
    pub strike_price: f64,
    /// 标的期货合约。
    #[ts(type = "string")]
    pub underlying: InstrumentId,
    /// 到期日（来自 CTP 合约表）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expiry_date: Option<NaiveDate>,
    /// 卖方保证金率；缺省时沿用品种的 `margin_rate`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sell_margin_rate: Option<f64>,
}

/// 从合约代码解析出的期权信息。
#[derive(Debug, Clone, PartialEq)]
pub struct OptionCode {
    /// 标的期货合约（如 `rb2612`）。
    pub underlying: InstrumentId,
    pub option_type: OptionType,
    pub strike_price: f64,
}

/// 解析期权代码，返回 `(标的代码, 看涨看跌, 行权价)`。
///
/// 无法识别时返回 `None`（期货代码会走这个分支）。
pub fn parse_option_symbol(symbol: &str) -> Option<(String, OptionType, f64)> {
    let s = symbol.trim();
    if s.is_empty() {
        return None;
    }
    // 大商所/中金所：product+YYMM-C-strike
    if let [head, kind, strike] = s.split('-').collect::<Vec<_>>().as_slice() {
        let option_type = parse_kind(kind)?;
        let strike = parse_strike(strike)?;
        if !valid_underlying_head(head) {
            return None;
        }
        return Some((head.to_string(), option_type, strike));
    }
    // 上期所/郑商所：product+month+C/P+strike
    let prefix_len = s
        .char_indices()
        .find(|(_, c)| !c.is_ascii_alphabetic())
        .map(|(i, _)| i)?;
    if prefix_len == 0 {
        return None;
    }
    let prefix = &s[..prefix_len];
    let rest = &s[prefix_len..];
    let month_len = rest.chars().take_while(|c| c.is_ascii_digit()).count();
    if !(3..=4).contains(&month_len) {
        return None;
    }
    let month = &rest[..month_len];
    let after = &rest[month_len..];
    let kind = after.chars().next()?;
    let option_type = parse_kind_char(kind)?;
    let strike = parse_strike(&after[kind.len_utf8()..])?;
    Some((format!("{prefix}{month}"), option_type, strike))
}

fn valid_underlying_head(head: &str) -> bool {
    let prefix_len = head
        .char_indices()
        .find(|(_, c)| !c.is_ascii_alphabetic())
        .map(|(i, _)| i)
        .unwrap_or(head.len());
    if prefix_len == 0 {
        return false;
    }
    let digits = &head[prefix_len..];
    (3..=4).contains(&digits.len()) && digits.chars().all(|c| c.is_ascii_digit())
}

fn parse_kind(s: &str) -> Option<OptionType> {
    let mut chars = s.chars();
    let c = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    parse_kind_char(c)
}

fn parse_kind_char(c: char) -> Option<OptionType> {
    match c.to_ascii_uppercase() {
        'C' => Some(OptionType::Call),
        'P' => Some(OptionType::Put),
        _ => None,
    }
}

fn parse_strike(s: &str) -> Option<f64> {
    if s.is_empty() || !s.chars().all(|c| c.is_ascii_digit() || c == '.') {
        return None;
    }
    let v: f64 = s.parse().ok()?;
    (v > 0.0).then_some(v)
}

impl InstrumentId {
    /// 若当前合约是期权，解析出标的、方向与行权价。
    pub fn option_code(&self) -> Option<OptionCode> {
        let (underlying, option_type, strike_price) = parse_option_symbol(self.symbol())?;
        Some(OptionCode {
            underlying: InstrumentId::new(self.exchange(), underlying),
            option_type,
            strike_price,
        })
    }

    pub fn is_option(&self) -> bool {
        self.option_code().is_some()
    }
}

/// Black-76 定价结果与希腊值。
///
/// `theta` 为每年时间价值衰减，`vega` 为波动率变动 1.0（100 个百分点）的敏感度，
/// `rho` 为无风险利率变动 1.0 的敏感度；界面展示时自行缩放。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct OptionGreeks {
    pub price: f64,
    pub delta: f64,
    pub gamma: f64,
    pub vega: f64,
    pub theta: f64,
    pub rho: f64,
}

/// Black-76 期权价格。
///
/// - `forward`：标的期货价格
/// - `strike`：行权价
/// - `t`：到期时间（年）
/// - `r`：无风险利率
/// - `sigma`：波动率（如 0.2 = 20%）
pub fn black76(
    forward: f64,
    strike: f64,
    t: f64,
    r: f64,
    sigma: f64,
    option_type: OptionType,
) -> Option<f64> {
    if forward <= 0.0 || strike <= 0.0 {
        return None;
    }
    if t <= 0.0 {
        return Some(intrinsic(forward, strike, option_type));
    }
    if sigma <= 0.0 {
        return None;
    }
    let (d1, d2) = d1_d2(forward, strike, t, sigma);
    let df = (-r * t).exp();
    let price = match option_type {
        OptionType::Call => df * (forward * norm_cdf(d1) - strike * norm_cdf(d2)),
        OptionType::Put => df * (strike * norm_cdf(-d2) - forward * norm_cdf(-d1)),
    };
    Some(price.max(0.0))
}

/// Black-76 价格与全部一阶/二阶希腊值。
pub fn black76_greeks(
    forward: f64,
    strike: f64,
    t: f64,
    r: f64,
    sigma: f64,
    option_type: OptionType,
) -> Option<OptionGreeks> {
    let price = black76(forward, strike, t, r, sigma, option_type)?;
    if t <= 0.0 {
        let delta = match option_type {
            OptionType::Call if forward > strike => 1.0,
            OptionType::Put if forward < strike => -1.0,
            _ => 0.0,
        };
        return Some(OptionGreeks {
            price,
            delta,
            gamma: 0.0,
            vega: 0.0,
            theta: 0.0,
            rho: 0.0,
        });
    }
    let (d1, _d2) = d1_d2(forward, strike, t, sigma);
    let df = (-r * t).exp();
    let pdf = norm_pdf(d1);
    let sqrt_t = t.sqrt();
    let delta = match option_type {
        OptionType::Call => df * norm_cdf(d1),
        OptionType::Put => -df * norm_cdf(-d1),
    };
    let gamma = df * pdf / (forward * sigma * sqrt_t);
    let vega = df * forward * pdf * sqrt_t;
    // Black-76 的时间衰减：买卖期权都等于「-(折现标的×pdf×σ)/(2√T) + r×价格」。
    let theta = -df * forward * pdf * sigma / (2.0 * sqrt_t) + r * price;
    let rho = -t * price;
    Some(OptionGreeks {
        price,
        delta,
        gamma,
        vega,
        theta,
        rho,
    })
}

/// 由市场价反解隐含波动率（二分法，稳健且无需导数）。
pub fn implied_volatility(
    market_price: f64,
    forward: f64,
    strike: f64,
    t: f64,
    r: f64,
    option_type: OptionType,
) -> Option<f64> {
    if market_price <= 0.0 || t <= 0.0 {
        return None;
    }
    let intrinsic = (-r * t).exp() * intrinsic(forward, strike, option_type);
    if market_price < intrinsic - 1e-10 {
        return None;
    }
    let mut lo = 1e-4;
    let mut hi = 5.0;
    let price_at = |sigma: f64| black76(forward, strike, t, r, sigma, option_type);
    if price_at(hi)? <= market_price {
        return Some(hi);
    }
    for _ in 0..120 {
        let mid = 0.5 * (lo + hi);
        match price_at(mid) {
            Some(p) if p < market_price => lo = mid,
            Some(_) => hi = mid,
            None => return None,
        }
        if hi - lo < 1e-8 {
            break;
        }
    }
    Some(0.5 * (lo + hi))
}

/// 到期时间（年），按 365 天折算，已到期返回 0。
pub fn years_to_expiry(expiry: NaiveDate, today: NaiveDate) -> f64 {
    let days = (expiry - today).num_days();
    (days.max(0) as f64) / 365.0
}

fn intrinsic(forward: f64, strike: f64, option_type: OptionType) -> f64 {
    match option_type {
        OptionType::Call => (forward - strike).max(0.0),
        OptionType::Put => (strike - forward).max(0.0),
    }
}

fn d1_d2(forward: f64, strike: f64, t: f64, sigma: f64) -> (f64, f64) {
    let sqrt_t = t.sqrt();
    let d1 = ((forward / strike).ln() + 0.5 * sigma * sigma * t) / (sigma * sqrt_t);
    (d1, d1 - sigma * sqrt_t)
}

fn norm_pdf(x: f64) -> f64 {
    (-0.5 * x * x).exp() / (2.0 * PI).sqrt()
}

fn norm_cdf(x: f64) -> f64 {
    0.5 * (1.0 + erf(x * FRAC_1_SQRT_2))
}

/// Abramowitz & Stegun 7.1.26，最大误差约 1.5e-7，足够期权定价使用。
fn erf(x: f64) -> f64 {
    let sign = if x < 0.0 { -1.0 } else { 1.0 };
    let x = x.abs();
    let t = 1.0 / (1.0 + 0.327_591_1 * x);
    let y = 1.0
        - (((((1.061_405_429 * t - 1.453_152_027) * t) + 1.421_413_741) * t - 0.284_496_736) * t
            + 0.254_829_592)
            * t
            * (-x * x).exp();
    sign * y
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_exchange_styles() {
        let (underlying, kind, strike) = parse_option_symbol("rb2612C2750").unwrap();
        assert_eq!(underlying, "rb2612");
        assert_eq!(kind, OptionType::Call);
        assert_eq!(strike, 2750.0);

        let (underlying, kind, strike) = parse_option_symbol("m2612-C-3000").unwrap();
        assert_eq!(underlying, "m2612");
        assert_eq!(kind, OptionType::Call);
        assert_eq!(strike, 3000.0);

        let (underlying, kind, strike) = parse_option_symbol("SR612P6000").unwrap();
        assert_eq!(underlying, "SR612");
        assert_eq!(kind, OptionType::Put);
        assert_eq!(strike, 6000.0);

        assert!(parse_option_symbol("rb2601").is_none());
        assert!(parse_option_symbol("rb2612X2750").is_none());
    }

    #[test]
    fn instrument_option_code_is_resolved() {
        let id: InstrumentId = "rb2612C2750".parse().unwrap();
        assert_eq!(id.exchange(), "SHFE");
        let code = id.option_code().unwrap();
        assert_eq!(code.underlying.to_string(), "SHFE.rb2612");
        assert_eq!(code.option_type, OptionType::Call);
        assert_eq!(code.strike_price, 2750.0);

        let dce: InstrumentId = "m2612-C-3000".parse().unwrap();
        assert_eq!(dce.exchange(), "DCE");
        assert_eq!(
            dce.option_code().unwrap().underlying.to_string(),
            "DCE.m2612"
        );

        let czce: InstrumentId = "SR612C6000".parse().unwrap();
        assert_eq!(czce.exchange(), "CZCE");
        assert_eq!(
            czce.option_code().unwrap().underlying.to_string(),
            "CZCE.SR612"
        );
    }

    #[test]
    fn black76_reference_value() {
        // F=K=100, T=1, r=0, sigma=0.2 → 7.9656（Black-Scholes 平价特例）
        let p = black76(100.0, 100.0, 1.0, 0.0, 0.2, OptionType::Call).unwrap();
        assert!((p - 7.9656).abs() < 1e-3);
        let p = black76(100.0, 100.0, 1.0, 0.0, 0.2, OptionType::Put).unwrap();
        assert!((p - 7.9656).abs() < 1e-3);
    }

    #[test]
    fn put_call_parity_holds() {
        let (f, k, t, r, sigma) = (105.0, 100.0, 0.5, 0.03, 0.25);
        let call = black76(f, k, t, r, sigma, OptionType::Call).unwrap();
        let put = black76(f, k, t, r, sigma, OptionType::Put).unwrap();
        let lhs = call - put;
        let rhs = (-r * t).exp() * (f - k);
        assert!((lhs - rhs).abs() < 1e-10);
    }

    #[test]
    fn greeks_signs_and_iv_roundtrip() {
        let (f, k, t, r, sigma) = (100.0, 100.0, 1.0, 0.02, 0.2);
        let g = black76_greeks(f, k, t, r, sigma, OptionType::Call).unwrap();
        assert!(g.price > 0.0);
        assert!(g.delta > 0.0 && g.delta < 1.0);
        assert!(g.gamma > 0.0);
        assert!(g.vega > 0.0);
        assert!(g.theta < 0.0);

        let iv = implied_volatility(g.price, f, k, t, r, OptionType::Call).unwrap();
        assert!((iv - sigma).abs() < 1e-6);
    }

    #[test]
    fn theta_matches_finite_difference() {
        let (f, k, t, r, sigma) = (100.0, 100.0, 1.0, 0.05, 0.2);
        for kind in [OptionType::Call, OptionType::Put] {
            let p1 = black76(f, k, t, r, sigma, kind).unwrap();
            let p2 = black76(f, k, t + 1e-5, r, sigma, kind).unwrap();
            let theta = black76_greeks(f, k, t, r, sigma, kind).unwrap().theta;
            let fd = (p2 - p1) / 1e-5;
            assert!(
                (theta + fd).abs() < 1e-3,
                "{kind:?}: theta={theta}, fd={fd}"
            );
        }
    }

    #[test]
    fn expired_option_returns_intrinsic() {
        let g = black76_greeks(110.0, 100.0, 0.0, 0.02, 0.2, OptionType::Call).unwrap();
        assert_eq!(g.price, 10.0);
        assert_eq!(g.delta, 1.0);
        let p = black76(90.0, 100.0, -0.1, 0.0, 0.2, OptionType::Put).unwrap();
        assert_eq!(p, 10.0);
    }
}
