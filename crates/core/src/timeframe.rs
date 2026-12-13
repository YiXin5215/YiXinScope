//! K 线周期：会话驱动周期、实时合成周期与多周期取数共用的唯一标识。
//!
//! 只有 `1m/5m/15m/30m/1h` 参与实时合成（[`Timeframe::is_intraday`]）；
//! `tick` 由逐笔驱动，`1d` 由日线聚合承担，两者 `minutes()` 均为 `None`。
//!
//! 分桶口径：日内周期一律按自然日零点起的整数分钟截断，
//! 与 [`crate::Bar`] 落库周期一致；同一 tick 在 1m 与 5m、15m 上的归属互不重叠，
//! 因此「1m 之和 = 大周期」在跨周期边界处也成立。

use std::fmt;
use std::str::FromStr;

use chrono::{NaiveDateTime, Timelike};
use serde::{Deserialize, Serialize};

use crate::error::CoreError;

/// K 线周期。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Timeframe {
    #[serde(rename = "tick")]
    Tick,
    #[serde(rename = "1m")]
    M1,
    #[serde(rename = "5m")]
    M5,
    #[serde(rename = "15m")]
    M15,
    #[serde(rename = "30m")]
    M30,
    #[serde(rename = "1h")]
    H1,
    #[serde(rename = "1d")]
    D1,
}

impl Timeframe {
    /// 全部合法周期，按由细到粗排列：错误提示与配置校验共用。
    pub const ALL: [Timeframe; 7] = [
        Timeframe::Tick,
        Timeframe::M1,
        Timeframe::M5,
        Timeframe::M15,
        Timeframe::M30,
        Timeframe::H1,
        Timeframe::D1,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Timeframe::Tick => "tick",
            Timeframe::M1 => "1m",
            Timeframe::M5 => "5m",
            Timeframe::M15 => "15m",
            Timeframe::M30 => "30m",
            Timeframe::H1 => "1h",
            Timeframe::D1 => "1d",
        }
    }

    /// 周期分钟数；`tick` 与 `1d` 不按分钟合成，返回 `None`。
    pub fn minutes(self) -> Option<i64> {
        match self {
            Timeframe::M1 => Some(1),
            Timeframe::M5 => Some(5),
            Timeframe::M15 => Some(15),
            Timeframe::M30 => Some(30),
            Timeframe::H1 => Some(60),
            Timeframe::Tick | Timeframe::D1 => None,
        }
    }

    /// 是否可实时合成：日内分钟周期为真。
    pub fn is_intraday(self) -> bool {
        self.minutes().is_some()
    }

    /// 把时间戳落到所属周期桶的起点（秒与纳秒同时清零）。
    ///
    /// 对齐基准是自然日零点，而非「当日首根 bar」：会话从盘中启动时，
    /// 首根锚点会随启动时刻漂移，与回放侧聚合结果对不上。
    pub fn bucket_start(self, dt: NaiveDateTime) -> Option<NaiveDateTime> {
        self.minutes().map(|m| floor_to_minutes(dt, m))
    }
}

/// 把时间戳按 `minutes` 分钟的整数倍截断（基准为自然日零点）。
///
/// 实时合成（[`crate::Timeframe::bucket_start`]）与离线聚合共用同一口径，
/// 否则同一笔 tick 在实盘与回放会落进不同桶，跨周期成交量对不上。
pub fn floor_to_minutes(dt: NaiveDateTime, minutes: i64) -> NaiveDateTime {
    let minutes = minutes.max(1);
    let minute_of_day = i64::from(dt.hour()) * 60 + i64::from(dt.minute());
    let floored = minute_of_day / minutes * minutes;
    let (hour, minute) = ((floored / 60) as u32, (floored % 60) as u32);
    dt.date()
        .and_hms_opt(hour, minute, 0)
        .map(|d| d.with_nanosecond(0).unwrap_or(d))
        .unwrap_or(dt)
}

/// 周期字符串 → 分钟数，如 `5m` → 5、`1h`/`60m` → 60、`4h` → 240。
///
/// 先走 [`Timeframe`] 的规范解析，再回落到通用的「数字 + 单位」解析：
/// 后者支持 `4h` 这类非标准周期；`1M`（月线）与 `1d` 不按分钟合成，返回 `None`。
/// 离线聚合与策略内多周期取数共用这一口径，避免两边对同一周期理解不一致。
pub fn period_minutes(period: &str) -> Option<i64> {
    if let Ok(tf) = period.parse::<Timeframe>() {
        return tf.minutes();
    }
    let p = period.trim();
    // 周期来自界面自由输入，可能混入中文/全角字符（如「1（」）。必须按字符边界
    // 切出末位单位：按字节长度 `len() - 1` 切会落在多字节字符中间，直接 panic。
    let (unit_at, unit) = p.char_indices().next_back()?;
    let digits = &p[..unit_at];
    let n: i64 = digits.parse().ok()?;
    match unit {
        'm' => Some(n),
        'h' | 'H' => n.checked_mul(60),
        _ => None,
    }
}

impl fmt::Display for Timeframe {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Timeframe {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let t = s.trim();
        // `1M` 是月线，不能被小写化后误判成 1 分钟，因此只对 `tick` 放宽大小写。
        let tf = if t.eq_ignore_ascii_case("tick") {
            Timeframe::Tick
        } else {
            match t {
                "1m" => Timeframe::M1,
                "5m" => Timeframe::M5,
                "15m" => Timeframe::M15,
                "30m" => Timeframe::M30,
                "1h" | "60m" => Timeframe::H1,
                "1d" | "day" => Timeframe::D1,
                _ => {
                    let legal: Vec<&str> = Timeframe::ALL.iter().map(|t| t.as_str()).collect();
                    return Err(CoreError::InvalidArgument(format!(
                        "无法解析 K 线周期: {s}（合法取值 {}）",
                        legal.join("/")
                    )));
                }
            }
        };
        Ok(tf)
    }
}

impl TryFrom<&str> for Timeframe {
    type Error = CoreError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        value.parse()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    fn dt(h: u32, m: u32, s: u32) -> NaiveDateTime {
        NaiveDate::from_ymd_opt(2026, 11, 19)
            .unwrap()
            .and_hms_opt(h, m, s)
            .unwrap()
    }

    #[test]
    fn parses_canonical_and_rejects_junk() {
        assert_eq!("1m".parse::<Timeframe>().unwrap(), Timeframe::M1);
        assert_eq!("15m".parse::<Timeframe>().unwrap(), Timeframe::M15);
        assert_eq!("1h".parse::<Timeframe>().unwrap(), Timeframe::H1);
        assert_eq!("60m".parse::<Timeframe>().unwrap(), Timeframe::H1);
        assert_eq!("TICK".parse::<Timeframe>().unwrap(), Timeframe::Tick);
        assert_eq!("1d".parse::<Timeframe>().unwrap(), Timeframe::D1);
        for bad in ["", "m", "1 h", "五分钟", "4h", "1M"] {
            assert!(bad.parse::<Timeframe>().is_err(), "{bad} 应解析失败");
        }
        // 错误信息必须列出合法取值，便于前端提示。
        let err = "4h".parse::<Timeframe>().unwrap_err().to_string();
        assert!(err.contains("1m/5m/15m/30m/1h/1d"));
    }

    #[test]
    fn buckets_floor_to_natural_day_boundaries() {
        assert_eq!(
            Timeframe::M5.bucket_start(dt(10, 37, 12)).unwrap(),
            dt(10, 35, 0)
        );
        assert_eq!(
            Timeframe::M15.bucket_start(dt(10, 37, 12)).unwrap(),
            dt(10, 30, 0)
        );
        assert_eq!(
            Timeframe::H1.bucket_start(dt(10, 37, 12)).unwrap(),
            dt(10, 0, 0)
        );
        // 跨零点不另起锚点：00:59 仍归 00:00 这一根。
        assert_eq!(
            Timeframe::H1.bucket_start(dt(0, 59, 59)).unwrap(),
            dt(0, 0, 0)
        );
        // tick 与日线不做分钟分桶。
        assert!(Timeframe::Tick.bucket_start(dt(10, 37, 0)).is_none());
        assert!(Timeframe::D1.bucket_start(dt(10, 37, 0)).is_none());
    }

    #[test]
    fn minutes_match_is_intraday() {
        assert_eq!(Timeframe::M1.minutes(), Some(1));
        assert_eq!(Timeframe::H1.minutes(), Some(60));
        assert!(!Timeframe::Tick.is_intraday());
        assert!(!Timeframe::D1.is_intraday());
        assert!(Timeframe::M30.is_intraday());
    }

    #[test]
    fn period_minutes_accepts_generic_intraday_periods() {
        assert_eq!(period_minutes("1m"), Some(1));
        assert_eq!(period_minutes("15m"), Some(15));
        assert_eq!(period_minutes("1h"), Some(60));
        assert_eq!(period_minutes("60m"), Some(60));
        // 非标准周期按「数字 + 单位」兜底。
        assert_eq!(period_minutes("4h"), Some(240));
        assert_eq!(period_minutes("4H"), Some(240));
        // 日线/月线/非法输入不参与分钟合成。
        assert_eq!(period_minutes("1d"), None);
        assert_eq!(period_minutes("1M"), None);
        assert_eq!(period_minutes("m"), None);
        assert_eq!(period_minutes("1（"), None);
    }
}
