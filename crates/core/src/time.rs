//! 交易日模型。
//!
//! CTP 的 `TradingDay` 与自然日不同：
//! - 夜盘（21:00 起，最晚到次日 02:30）的成交归属于**下一个交易日**；
//! - 周五夜盘归属下周一（遇节假日顺延）；
//! - 所有「按日」统计（日内盈亏、平今费率、结算、夏普日收益）必须用交易日。
//!
//! 本模块只处理「周末 + 法定节假日」两种非交易日；节假日表由配置注入
//! （`config/trading_calendar.toml`），未配置时仅按周末推断，期货交易所的
//! 临时休市请通过配置补充。

use std::collections::HashSet;

use chrono::{Datelike, Duration, NaiveDate, NaiveDateTime, Timelike};
use serde::{Deserialize, Serialize};

/// 夜盘起点（含）。18:00 是保守下限，覆盖 20:55 集合竞价与 21:00 开盘。
const NIGHT_START_HOUR: u32 = 18;
/// 夜盘跨日终点（不含）。
const NIGHT_END_HOUR: u32 = 3;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TradingCalendar {
    /// 法定节假日 / 交易所休市日。
    #[serde(default)]
    pub holidays: HashSet<NaiveDate>,
}

impl TradingCalendar {
    pub fn new(holidays: impl IntoIterator<Item = NaiveDate>) -> Self {
        TradingCalendar {
            holidays: holidays.into_iter().collect(),
        }
    }

    /// 工作日且非节假日。
    pub fn is_trading_day(&self, date: NaiveDate) -> bool {
        !matches!(date.weekday(), chrono::Weekday::Sat | chrono::Weekday::Sun)
            && !self.holidays.contains(&date)
    }

    /// 严格晚于 `date` 的下一个交易日。
    pub fn next_trading_day(&self, date: NaiveDate) -> NaiveDate {
        let mut d = date + Duration::days(1);
        for _ in 0..370 {
            if self.is_trading_day(d) {
                return d;
            }
            d += Duration::days(1);
        }
        d
    }

    /// 自然时间 → 归属交易日。
    pub fn trading_day_of(&self, dt: NaiveDateTime) -> NaiveDate {
        let date = dt.date();
        let h = dt.time().hour();
        if h >= NIGHT_START_HOUR {
            self.next_trading_day(date)
        } else if h < NIGHT_END_HOUR {
            // 凌晨属于前一日夜盘：取「前一日 + 1 个交易日」。
            self.next_trading_day(date - Duration::days(1))
        } else if self.is_trading_day(date) {
            date
        } else {
            self.next_trading_day(date)
        }
    }
}

/// `NaiveDate` → `20261115` 形式的整数（Parquet / SQLite / CTP 都用这个）。
pub fn ymd_i32(date: NaiveDate) -> i32 {
    date.year() * 10_000 + date.month() as i32 * 100 + date.day() as i32
}

/// 反向转换；非法值返回 `None`。
pub fn from_ymd_i32(v: i32) -> Option<NaiveDate> {
    let y = v / 10_000;
    let m = (v / 100) % 100;
    let d = v % 100;
    NaiveDate::from_ymd_opt(y, m as u32, d as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dt(s: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S").unwrap()
    }

    #[test]
    fn night_session_belongs_to_next_trading_day() {
        let cal = TradingCalendar::default();
        // 周四夜盘 → 周五交易日
        assert_eq!(
            cal.trading_day_of(dt("2026-11-12 21:30:00")),
            dt("2026-11-13 00:00:00").date()
        );
        // 周五夜盘 → 下周一
        assert_eq!(
            cal.trading_day_of(dt("2026-11-13 22:00:00")),
            dt("2026-11-16 00:00:00").date()
        );
        // 周六凌晨（周五夜盘延续）→ 下周一
        assert_eq!(
            cal.trading_day_of(dt("2026-11-14 01:20:00")),
            dt("2026-11-16 00:00:00").date()
        );
    }

    #[test]
    fn day_session_uses_natural_date() {
        let cal = TradingCalendar::default();
        assert_eq!(
            cal.trading_day_of(dt("2026-11-13 10:15:00")),
            dt("2026-11-13 00:00:00").date()
        );
        // 周六白天不是交易日 → 顺延
        assert_eq!(
            cal.trading_day_of(dt("2026-11-14 10:00:00")),
            dt("2026-11-16 00:00:00").date()
        );
    }

    #[test]
    fn holidays_are_skipped() {
        let cal = TradingCalendar::new([dt("2026-11-16 00:00:00").date()]);
        assert_eq!(
            cal.trading_day_of(dt("2026-11-13 22:00:00")),
            dt("2026-11-17 00:00:00").date()
        );
    }

    #[test]
    fn ymd_roundtrip() {
        let d = NaiveDate::from_ymd_opt(2026, 1, 5).unwrap();
        assert_eq!(ymd_i32(d), 20260105);
        assert_eq!(from_ymd_i32(20260105), Some(d));
        assert_eq!(from_ymd_i32(20261305), None);
    }
}
