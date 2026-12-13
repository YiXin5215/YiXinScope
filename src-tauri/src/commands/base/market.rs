//! 行情：K 线视图、自选报价与合约代码规范化。

use serde::Serialize;
use tauri::State;
use yixin_data::{aggregate_bars, aggregate_daily_bars};

use crate::state::{err, AppState};

#[derive(Serialize, ts_rs::TS)]
pub(crate) struct MarketBar {
    dt: String,
    open: f64,
    high: f64,
    low: f64,
    close: f64,
    volume: i64,
    open_interest: i64,
}

#[derive(Serialize, ts_rs::TS)]
pub(crate) struct MarketView {
    instrument: String,
    name: String,
    period: String,
    tick_size: f64,
    bars: Vec<MarketBar>,
    last: Option<f64>,
    prev_close: Option<f64>,
    change: Option<f64>,
    change_pct: Option<f64>,
    open: Option<f64>,
    high: Option<f64>,
    low: Option<f64>,
    volume: i64,
    open_interest: i64,
}

#[derive(Serialize, ts_rs::TS)]
pub(crate) struct MarketQuote {
    instrument: String,
    period: String,
    last: f64,
    change_pct: f64,
    volume: i64,
    open_interest: i64,
}

/// 日线只显示日期，分钟线带上时分。
fn bar_dt(dt: chrono::NaiveDateTime) -> String {
    if dt.time() == chrono::NaiveTime::MIN {
        dt.format("%Y-%m-%d").to_string()
    } else {
        dt.format("%Y-%m-%d %H:%M").to_string()
    }
}

/// 由一组 K 线生成报价：末根收盘价、相对上一交易日收盘的涨跌幅、末根成交量与持仓量。
fn quote_from(
    instrument: &str,
    period: &str,
    bars: &[yixin_core::Bar],
    tick: f64,
) -> Option<MarketQuote> {
    let last = bars.last()?;
    let last_px = last.close.to_f64(tick);
    let prev = bars
        .iter()
        .rev()
        .find(|b| b.trading_day < last.trading_day)
        .map(|b| b.close.to_f64(tick));
    let change_pct = match prev {
        Some(p) if p != 0.0 => (last_px - p) / p * 100.0,
        _ => 0.0,
    };
    Some(MarketQuote {
        instrument: instrument.to_string(),
        period: period.to_string(),
        last: last_px,
        change_pct,
        volume: last.volume,
        open_interest: last.open_interest,
    })
}

/// 派生周期在报价列表中的固定顺序，保证前端周期切换顺序稳定。
fn period_rank(period: &str) -> usize {
    match period {
        "1m" => 0,
        "5m" => 1,
        "15m" => 2,
        "30m" => 3,
        "1h" => 4,
        "1d" => 5,
        "1w" => 6,
        "1M" => 7,
        _ => 8,
    }
}

/// 自选合约的报价：只读取 1m/1d 原始数据，其余周期在内存中实时合成。
#[tauri::command]
pub(crate) fn market_overview(state: State<'_, AppState>) -> Result<Vec<MarketQuote>, String> {
    let datasets = state.data().datasets().map_err(err)?;
    // 按合约汇总磁盘上可用的原始周期；派生周期目录会被清理，这里不再依赖它们。
    let mut sources: std::collections::BTreeMap<String, (bool, bool)> =
        std::collections::BTreeMap::new();
    for key in datasets {
        let Some((instrument, period)) = key.rsplit_once('/') else {
            continue;
        };
        let entry = sources
            .entry(instrument.to_string())
            .or_insert((false, false));
        match period {
            "1m" => entry.0 = true,
            "1d" => entry.1 = true,
            _ => {}
        }
    }

    let data = state.data();
    let specs = state.specs();
    let mut out = Vec::new();
    for (instrument, (has_1m, has_1d)) in sources {
        let Ok(id) = instrument.parse::<yixin_core::InstrumentId>() else {
            continue;
        };
        let tick = specs.tick_size(&id);
        if has_1m {
            // 2400 根 1m 足以覆盖当日统计，同时保证 5m/15m/30m/1h 的末根完整。
            if let Ok(bars) = data.market_bars(&instrument, "1m", 2400) {
                if let Some(q) = quote_from(&instrument, "1m", &bars, tick) {
                    out.push(q);
                }
                for period in ["5m", "15m", "30m", "1h"] {
                    if let Ok(derived) = aggregate_bars(&bars, period) {
                        if let Some(q) = quote_from(&instrument, period, &derived, tick) {
                            out.push(q);
                        }
                    }
                }
            }
        }
        if has_1d {
            if let Ok(bars) = data.market_bars(&instrument, "1d", 400) {
                if let Some(q) = quote_from(&instrument, "1d", &bars, tick) {
                    out.push(q);
                }
                for period in ["1w", "1M"] {
                    if let Ok(derived) = aggregate_daily_bars(&bars, period) {
                        if let Some(q) = quote_from(&instrument, period, &derived, tick) {
                            out.push(q);
                        }
                    }
                }
            }
        }
    }
    out.sort_by(|a, b| {
        a.instrument
            .cmp(&b.instrument)
            .then_with(|| period_rank(&a.period).cmp(&period_rank(&b.period)))
    });
    Ok(out)
}

/// 单合约行情：最近 `limit` 根 bar + 当日汇总（今开/最高/最低/成交量/持仓量）。
#[tauri::command]
pub(crate) fn get_market(
    state: State<'_, AppState>,
    instrument: String,
    period: String,
    limit: Option<usize>,
) -> Result<MarketView, String> {
    let id: yixin_core::InstrumentId = instrument
        .parse()
        .map_err(|e| format!("合约非法 {instrument}: {e}"))?;
    let tick = state.specs().tick_size(&id);
    let name = state
        .specs()
        .get(&id)
        .map(|s| s.name.clone())
        .unwrap_or_default();
    let keep = limit.unwrap_or(180).clamp(1, 2_000);
    // 非 1m/1d 周期由服务层基于 1m/1d 实时合成，返回的尾段足够覆盖当日统计与展示。
    let all = state
        .data()
        .market_bars(&instrument, &period, keep)
        .map_err(err)?;
    if all.is_empty() {
        return Err(format!("{instrument} {period} 没有行情数据"));
    }

    let last_bar = all.last().expect("已判空");
    let day = last_bar.trading_day;

    let mut open = None;
    let mut high = f64::MIN;
    let mut low = f64::MAX;
    let mut volume = 0i64;
    for b in all.iter().filter(|b| b.trading_day == day) {
        if open.is_none() {
            open = Some(b.open.to_f64(tick));
        }
        high = high.max(b.high.to_f64(tick));
        low = low.min(b.low.to_f64(tick));
        volume += b.volume;
    }

    let last = last_bar.close.to_f64(tick);
    let prev_close = all
        .iter()
        .rev()
        .find(|b| b.trading_day < day)
        .map(|b| b.close.to_f64(tick));
    let change = prev_close.map(|p| last - p);
    let change_pct = match (prev_close, change) {
        (Some(p), Some(c)) if p != 0.0 => Some(c / p * 100.0),
        _ => None,
    };

    let start = all.len().saturating_sub(keep);
    let bars = all[start..]
        .iter()
        .map(|b| MarketBar {
            dt: bar_dt(b.dt),
            open: b.open.to_f64(tick),
            high: b.high.to_f64(tick),
            low: b.low.to_f64(tick),
            close: b.close.to_f64(tick),
            volume: b.volume,
            open_interest: b.open_interest,
        })
        .collect();

    Ok(MarketView {
        instrument: id.to_string(),
        name,
        period,
        tick_size: tick,
        bars,
        last: Some(last),
        prev_close,
        change,
        change_pct,
        open,
        high: Some(high),
        low: Some(low),
        volume,
        open_interest: last_bar.open_interest,
    })
}

/// 把用户输入的合约代码规范成「交易所.合约」写法（`SHFE.rb2601`/`CZCE.MA605`）。
#[tauri::command]
pub(crate) fn normalize_instrument(instrument: String) -> Result<String, String> {
    instrument
        .trim()
        .parse::<yixin_core::InstrumentId>()
        .map(|id| id.to_string())
        .map_err(|e| format!("合约非法 {instrument}: {e}"))
}
