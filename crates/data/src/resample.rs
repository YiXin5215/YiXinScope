//! 由细粒度 K 线合成粗粒度周期（目前用于 1 分钟 → 其他分钟周期）。

use std::collections::BTreeMap;

use chrono::{Datelike, NaiveDate, NaiveDateTime};
use yixin_core::Bar;
use yixin_core::timeframe::floor_to_minutes;

use crate::error::{DataError, Result};

/// 仅这两个周期允许落盘，其余周期一律在读取时实时合成。
pub const PERSISTED_PERIODS: [&str; 2] = ["1m", "1d"];

/// 是否是需要持久化的原始周期。
pub fn is_persisted_period(period: &str) -> bool {
    PERSISTED_PERIODS.contains(&period)
}

/// 周期字符串 → 分钟数，如 `5m` → 5、`1h`/`60m` → 60、`4h` → 240。
///
/// 先走 [`yixin_core::Timeframe`] 的规范解析，再回落到通用的「数字 + 单位」解析：
/// 后者支持 `4h` 这类非标准周期，`1M` 表示月线、不在此列。
pub fn period_minutes(period: &str) -> Option<i64> {
    yixin_core::timeframe::period_minutes(period)
}

/// 把 1 分钟等细粒度 K 线按 `target_period` 合成。
///
/// 分桶基准是自然日零点起的整数分钟（[`yixin_core::timeframe::floor_to_minutes`]），
/// 与实时合成同一口径：会话从盘中启动也不会因为「当日首根 bar」漂移而错桶。
/// 同一桶内 `open` 取首根、`close` 取末根、`high`/`low` 取极值，成交量累加，
/// 持仓量取最后一根。
pub fn aggregate_bars(bars: &[Bar], target_period: &str) -> Result<Vec<Bar>> {
    let minutes = period_minutes(target_period)
        .filter(|n| *n > 0)
        .ok_or_else(|| DataError::Schema(format!("不支持合成到周期 {target_period}")))?;

    let mut sorted: Vec<&Bar> = bars.iter().collect();
    sorted.sort_by_key(|b| b.dt);

    let mut groups: BTreeMap<(NaiveDate, NaiveDateTime), Vec<&Bar>> = BTreeMap::new();
    for bar in &sorted {
        let start = floor_to_minutes(bar.dt, minutes);
        groups
            .entry((bar.trading_day, start))
            .or_default()
            .push(bar);
    }

    let mut out = Vec::with_capacity(groups.len());
    for ((trading_day, start), group) in groups {
        out.push(merge_group(&group, trading_day, start));
    }
    Ok(out)
}

/// 日线 → 周线（ISO 周）/ 月线（自然月）合成。
pub fn aggregate_daily_bars(bars: &[Bar], target_period: &str) -> Result<Vec<Bar>> {
    if target_period != "1w" && target_period != "1M" {
        return Err(DataError::Schema(format!(
            "不支持从日线合成周期 {target_period}"
        )));
    }

    let mut sorted: Vec<&Bar> = bars.iter().collect();
    sorted.sort_by_key(|b| b.dt);

    let mut groups: BTreeMap<(i32, u32), Vec<&Bar>> = BTreeMap::new();
    for bar in &sorted {
        let key = if target_period == "1w" {
            let week = bar.trading_day.iso_week();
            (week.year(), week.week())
        } else {
            (bar.trading_day.year(), bar.trading_day.month())
        };
        groups.entry(key).or_default().push(bar);
    }

    let mut out = Vec::with_capacity(groups.len());
    for (_, group) in groups {
        let Some(first) = group.first() else {
            continue;
        };
        out.push(merge_group(&group, first.trading_day, first.dt));
    }
    Ok(out)
}

/// 合并同一时间桶内的 K 线：首根开盘、末根收盘、极值高低、成交量累加、末根持仓。
fn merge_group(group: &[&Bar], trading_day: NaiveDate, dt: NaiveDateTime) -> Bar {
    let (Some(first), Some(last)) = (group.first(), group.last()) else {
        unreachable!("empty bar group");
    };
    let high = group
        .iter()
        .map(|b| b.high)
        .max()
        .expect("group is not empty");
    let low = group
        .iter()
        .map(|b| b.low)
        .min()
        .expect("group is not empty");
    let volume: i64 = group.iter().map(|b| b.volume).sum();
    let mut merged = Bar::new(
        first.instrument.clone(),
        trading_day,
        dt,
        first.open,
        high,
        low,
        last.close,
        volume,
        last.open_interest,
    );
    merged.limit_up = last.limit_up;
    merged.limit_down = last.limit_down;
    merged
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;
    use yixin_core::{InstrumentId, Price};

    fn bar(inst: &InstrumentId, day: NaiveDate, hour: u32, minute: u32) -> Bar {
        let dt = day.and_hms_opt(hour, minute, 0).expect("valid date time");
        let base = 3000 + hour as i64 * 10 + minute as i64;
        Bar::new(
            inst.clone(),
            day,
            dt,
            Price(base),
            Price(base + 5),
            Price(base - 5),
            Price(base + 2),
            10,
            100,
        )
    }

    #[test]
    fn parses_minute_and_hour_periods() {
        assert_eq!(period_minutes("1m"), Some(1));
        assert_eq!(period_minutes("15m"), Some(15));
        assert_eq!(period_minutes("1h"), Some(60));
        assert_eq!(period_minutes("4H"), Some(240));
        assert_eq!(period_minutes("1M"), None);
        assert_eq!(period_minutes("1d"), None);
        assert_eq!(period_minutes("m"), None);
    }

    #[test]
    fn non_ascii_period_is_rejected_without_panic() {
        // 界面自由输入可能带中文/全角字符，曾因按字节切末位字符而 panic。
        assert_eq!(period_minutes("1（"), None);
        assert_eq!(period_minutes("1m（"), None);
        assert_eq!(period_minutes("五分钟"), None);
        assert_eq!(period_minutes("1 h"), None);
    }

    #[test]
    fn aggregates_ohlcv_into_buckets() {
        let inst: InstrumentId = "SHFE.rb".parse().unwrap();
        let day = NaiveDate::from_ymd_opt(2026, 11, 12).unwrap();
        let bars: Vec<Bar> = (0..5).map(|m| bar(&inst, day, 9, m)).collect();

        let out = aggregate_bars(&bars, "5m").unwrap();
        assert_eq!(out.len(), 1);
        let merged = &out[0];
        assert_eq!(merged.dt, bars[0].dt);
        assert_eq!(merged.open, bars[0].open);
        assert_eq!(merged.close, bars[4].close);
        assert_eq!(merged.high, bars.iter().map(|b| b.high).max().unwrap());
        assert_eq!(merged.low, bars.iter().map(|b| b.low).min().unwrap());
        assert_eq!(merged.volume, 50);
        assert_eq!(merged.open_interest, bars[4].open_interest);
        assert_eq!(merged.trading_day, day);
    }

    #[test]
    fn night_session_buckets_cross_midnight() {
        let inst: InstrumentId = "SHFE.rb".parse().unwrap();
        let day = NaiveDate::from_ymd_opt(2026, 11, 13).unwrap();
        // 夜盘 21:00-00:59，交易日归属次日。
        let night = NaiveDate::from_ymd_opt(2026, 11, 12).unwrap();
        let night_bar = |hour: u32, minute: u32| {
            let mut b = bar(&inst, day, hour, minute);
            b.dt = night.and_hms_opt(hour, minute, 0).expect("valid date time");
            b
        };
        let bars = vec![
            night_bar(21, 0),
            night_bar(21, 30),
            night_bar(21, 59),
            bar(&inst, day, 0, 0),
        ];
        let out = aggregate_bars(&bars, "1h").unwrap();
        assert_eq!(out.len(), 2);
        assert_eq!(
            out[0].dt,
            night.and_hms_opt(21, 0, 0).expect("valid date time")
        );
        assert_eq!(out[0].volume, 30);
        assert_eq!(
            out[1].dt,
            day.and_hms_opt(0, 0, 0).expect("valid date time")
        );
        assert_eq!(out[1].volume, 10);
    }

    #[test]
    fn aggregates_daily_bars_into_weeks() {
        let inst: InstrumentId = "SHFE.rb".parse().unwrap();
        let days = [
            NaiveDate::from_ymd_opt(2026, 11, 9).unwrap(),
            NaiveDate::from_ymd_opt(2026, 11, 10).unwrap(),
            NaiveDate::from_ymd_opt(2026, 11, 16).unwrap(),
        ];
        let bars: Vec<Bar> = days.iter().map(|d| bar(&inst, *d, 9, 0)).collect();
        let out = aggregate_daily_bars(&bars, "1w").unwrap();
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].trading_day, days[0]);
        assert_eq!(out[0].open, bars[0].open);
        assert_eq!(out[0].close, bars[1].close);
        assert_eq!(out[0].volume, 20);
        assert_eq!(out[1].trading_day, days[2]);
    }

    #[test]
    fn aggregates_daily_bars_into_months() {
        let inst: InstrumentId = "SHFE.rb".parse().unwrap();
        let days = [
            NaiveDate::from_ymd_opt(2026, 10, 30).unwrap(),
            NaiveDate::from_ymd_opt(2026, 11, 2).unwrap(),
            NaiveDate::from_ymd_opt(2026, 11, 3).unwrap(),
        ];
        let bars: Vec<Bar> = days.iter().map(|d| bar(&inst, *d, 9, 0)).collect();
        let out = aggregate_daily_bars(&bars, "1M").unwrap();
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].trading_day, days[0]);
        assert_eq!(out[0].volume, 10);
        assert_eq!(out[1].trading_day, days[1]);
        assert_eq!(out[1].close, bars[2].close);
        assert_eq!(out[1].volume, 20);
    }

    #[test]
    fn only_one_minute_and_daily_are_persisted() {
        assert!(is_persisted_period("1m"));
        assert!(is_persisted_period("1d"));
        assert!(!is_persisted_period("5m"));
        assert!(!is_persisted_period("1w"));
    }

    #[test]
    fn rejects_non_minute_period() {
        let inst: InstrumentId = "SHFE.rb".parse().unwrap();
        let day = NaiveDate::from_ymd_opt(2026, 11, 12).unwrap();
        assert!(aggregate_bars(&[bar(&inst, day, 9, 0)], "1d").is_err());
    }
}
