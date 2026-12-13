//! 行情导入：模拟生成、CSV、在线历史（新浪/东财）与合约清单。

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use chrono::{NaiveDate, NaiveTime};
use yixin_core::{Bar, InstrumentId, Price, TradingCalendar};
use yixin_data::{MockConfig, MockMd};

use crate::dto::{DataResponse, SinaUpdate};
use crate::error::{AppError, AppResult};

use super::{DataService, parse_instrument, retain_range};

/// 东财合约清单缓存：交易所 → (拉取时刻, 全量合约)。
static CONTRACT_CACHE: OnceLock<Mutex<HashMap<String, (Instant, Vec<crate::dto::ContractRow>)>>> =
    OnceLock::new();

/// 缓存有效期；过期后尝试刷新，刷新失败则继续沿用旧数据。
const CONTRACT_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(30 * 60);

impl DataService {
    /// 生成确定性模拟日线（没有真实数据时用来跑通全链路）。
    pub fn generate_daily(
        &self,
        instrument: &str,
        period: &str,
        bars: usize,
        start: Option<NaiveDate>,
        seed: u64,
    ) -> AppResult<DataResponse> {
        if bars == 0 {
            return Err(AppError::Invalid("bars 必须大于 0".into()));
        }
        let id: InstrumentId = instrument
            .parse()
            .map_err(|e| AppError::Parse(format!("合约非法 {instrument}: {e}")))?;
        let tick_size = self.specs.tick_size(&id);
        let cfg = MockConfig {
            instrument: id.clone(),
            start_date: start
                .unwrap_or_else(|| NaiveDate::from_ymd_opt(2024, 1, 2).expect("内置日期合法")),
            bars,
            tick_size,
            seed,
            ..MockConfig::default()
        };
        let data = MockMd::new(cfg).bars();
        let written = self.store().append(&id, period, &data)?;
        tracing::info!(instrument = %id, period, written, "模拟日线已写入");
        self.describe(&id, period)
    }

    /// 导入 CSV：`date[,time],open,high,low,close,volume[,open_interest]`。
    ///
    /// 没有 csv 依赖，手写解析；报价按合约最小变动价位整数化。
    pub fn import_csv(
        &self,
        instrument: &str,
        period: &str,
        csv: &Path,
    ) -> AppResult<DataResponse> {
        let id: InstrumentId = instrument
            .parse()
            .map_err(|e| AppError::Parse(format!("合约非法 {instrument}: {e}")))?;
        let tick = self.specs.tick_size(&id);
        let text = std::fs::read_to_string(csv)?;
        let bars = parse_bars_csv(&text, &id, tick, &self.calendar)?;
        if bars.is_empty() {
            return Err(AppError::Invalid("CSV 没有有效数据行".into()));
        }
        let written = self.store().append(&id, period, &bars)?;
        tracing::info!(instrument = %id, period, written, "CSV 已导入");
        self.describe(&id, period)
    }

    /// 在线导入历史行情（免 Python、免终端）。
    ///
    /// `source` 取值：
    /// - `sina`：新浪期货。日线全历史（连续 `rb` → `RB0`、具体合约 `rb2601` → `RB2601`）；
    ///   1 分钟仅最近几个交易日（约 1000 根，源固定返回量）。
    /// - `eastmoney`：东财 1 分钟补缺（`push2his`，需区间）。部分网络环境对端重置连接。
    /// - `auto`：分钟先试东财、失败降级新浪；日线等价新浪。
    pub fn import_history(
        &self,
        instrument: &str,
        period: &str,
        source: &str,
        start: Option<NaiveDate>,
        end: Option<NaiveDate>,
    ) -> AppResult<DataResponse> {
        let id: InstrumentId = instrument
            .parse()
            .map_err(|e| AppError::Parse(format!("合约非法 {instrument}: {e}")))?;
        let tick = self.specs.tick_size(&id);
        if period != "1m" && period != "1d" {
            return Err(AppError::Invalid(format!(
                "在线导入仅支持 1m/1d（落盘周期），{period} 由读取时合成"
            )));
        }

        let bars = match (period, source.trim().to_ascii_lowercase().as_str()) {
            ("1d", "sina") | ("1d", "auto") => crate::fetch::sina_daily_bars(&id, tick)?,
            ("1m", "sina") => {
                let mut bars = crate::fetch::sina_minute_bars(&id, tick, &self.calendar)?;
                retain_range(&mut bars, start, end);
                bars
            }
            ("1m", "eastmoney") => {
                crate::fetch::eastmoney_minute_bars(&id, tick, &self.calendar, start, end)?
            }
            ("1m", "auto") => {
                // 东财近期补缺优先；对端不可达时降级新浪近几日。
                match crate::fetch::eastmoney_minute_bars(&id, tick, &self.calendar, start, end) {
                    Ok(bars) if !bars.is_empty() => bars,
                    Ok(_) => {
                        tracing::warn!(instrument = %id, "东财分钟返回为空，降级新浪");
                        let mut bars = crate::fetch::sina_minute_bars(&id, tick, &self.calendar)?;
                        retain_range(&mut bars, start, end);
                        bars
                    }
                    Err(em_err) => {
                        tracing::warn!(instrument = %id, error = %em_err, "东财分钟失败，降级新浪");
                        let mut bars = crate::fetch::sina_minute_bars(&id, tick, &self.calendar)?;
                        retain_range(&mut bars, start, end);
                        if bars.is_empty() {
                            return Err(em_err);
                        }
                        bars
                    }
                }
            }
            _ => {
                return Err(AppError::Invalid(format!(
                    "源 {source} 不支持 {period}；日线用 sina，分钟用 sina/eastmoney/auto"
                )));
            }
        };

        if bars.is_empty() {
            return Err(AppError::Invalid(format!(
                "{source} 没有返回 {instrument}/{period} 的有效数据（在线源深度有限）"
            )));
        }
        let written = self.store().append(&id, period, &bars)?;
        tracing::info!(
            instrument = %id,
            period,
            source,
            written,
            "在线历史行情已导入"
        );
        self.describe(&id, period)
    }

    /// 用新浪行情把已有 1m/1d 数据集补齐到最新。
    ///
    /// 只做「尾部追加」：早于已有最后一根的 bar 全部丢弃，不覆盖已导入的长历史；
    /// 已有最后一根会被刷新（可能是不完整的当前分钟/当日）。
    pub fn update_from_sina(&self, instrument: &str, period: &str) -> AppResult<SinaUpdate> {
        let id = parse_instrument(instrument)?;
        let period = period.trim();
        if period != "1m" && period != "1d" {
            return Err(AppError::Invalid(format!(
                "不支持更新周期 {period}，仅支持 1m 与 1d"
            )));
        }
        let store = self.store();
        if !store.dir_for(&id, period).exists() {
            return Err(AppError::Invalid(format!(
                "{id} 没有 {period} 数据集，请先导入后再更新"
            )));
        }
        let last_before = store.load_last(&id, period, 1)?.pop().map(|b| b.dt);
        let tick = self.specs.tick_size(&id);
        let bars = if period == "1m" {
            crate::fetch::sina_minute_bars(&id, tick, &self.calendar)?
        } else {
            crate::fetch::sina_daily_bars(&id, tick)?
        };
        let source_from = bars.first().map(|b| b.dt);

        let added = match last_before {
            Some(last) => {
                let fresh: Vec<Bar> = bars.into_iter().filter(|b| b.dt >= last).collect();
                let added = fresh.iter().filter(|b| b.dt > last).count();
                if !fresh.is_empty() {
                    store.append(&id, period, &fresh)?;
                }
                added
            }
            None => {
                let added = bars.len();
                store.append(&id, period, &bars)?;
                added
            }
        };
        let last_after = store.load_last(&id, period, 1)?.pop().map(|b| b.dt);

        // 缺口整日超出新浪覆盖范围时提示；同交易日内的缺口不在此判断。
        let label = if period == "1m" {
            "分钟线"
        } else {
            "日线"
        };
        let warning = match (last_before, source_from) {
            (Some(last), Some(first))
                if self.calendar.next_trading_day(last.date()) < first.date() =>
            {
                Some(format!(
                    "新浪仅覆盖 {} 之后的{label}，更早的缺口无法在线补齐",
                    first.format("%Y-%m-%d %H:%M")
                ))
            }
            _ => None,
        };

        let fmt =
            |dt: Option<chrono::NaiveDateTime>| dt.map(|d| d.format("%Y-%m-%d %H:%M").to_string());
        tracing::info!(instrument = %id, period, added, "数据已用新浪补齐");
        Ok(SinaUpdate {
            dataset: format!("{id}/{period}"),
            added,
            last_before: fmt(last_before),
            last_after: fmt(last_after),
            source_from: fmt(source_from),
            warning,
        })
    }

    /// 东财合约清单（自动翻页），可按品种代码前缀过滤（大小写不敏感）。
    ///
    /// 东财对短时间内的重复请求会直接断连（表现为「合约清单只能查一次」），
    /// 因此按交易所缓存结果：30 分钟内直接命中缓存，刷新失败时回退旧缓存。
    pub fn list_contracts(
        &self,
        exchange: &str,
        product: &str,
    ) -> AppResult<Vec<crate::dto::ContractRow>> {
        let key = exchange.to_ascii_uppercase();
        let cache = CONTRACT_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        let cached = cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .cloned();
        let mut rows = match cached {
            Some((at, rows)) if at.elapsed() < CONTRACT_CACHE_TTL => rows,
            stale => match crate::fetch::eastmoney_contracts(exchange) {
                Ok(rows) => {
                    cache
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(key, (Instant::now(), rows.clone()));
                    rows
                }
                Err(e) => match stale {
                    Some((_, rows)) => {
                        tracing::warn!(exchange, error = %e, "东财合约清单刷新失败，沿用缓存");
                        rows
                    }
                    None => return Err(e),
                },
            },
        };
        let p = product.trim().to_ascii_lowercase();
        if !p.is_empty() {
            rows.retain(|r| r.code.to_ascii_lowercase().starts_with(&p));
        }
        Ok(rows)
    }
}

fn parse_bars_csv(
    text: &str,
    id: &InstrumentId,
    tick: f64,
    calendar: &TradingCalendar,
) -> AppResult<Vec<Bar>> {
    // Excel 导出的 CSV 常带 UTF-8 BOM，不去掉会导致表头首列匹配失败。
    let text = text.trim_start_matches('\u{feff}');
    let mut lines = text.lines().filter(|l| !l.trim().is_empty());
    let header = lines
        .next()
        .ok_or_else(|| AppError::Parse("CSV 为空".into()))?;
    let cols: Vec<String> = header
        .split(',')
        .map(|c| c.trim().trim_matches('"').to_ascii_lowercase())
        .collect();
    let idx = |name: &str| cols.iter().position(|c| c == name);
    let (Some(i_date), Some(i_open), Some(i_high), Some(i_low), Some(i_close), Some(i_vol)) = (
        idx("date").or_else(|| idx("datetime")),
        idx("open"),
        idx("high"),
        idx("low"),
        idx("close"),
        idx("volume"),
    ) else {
        return Err(AppError::Parse(
            "CSV 需要包含 date/datetime,open,high,low,close,volume 列".into(),
        ));
    };
    let i_time = idx("time");
    let i_oi = idx("open_interest").or_else(|| idx("oi"));

    let mut out = Vec::new();
    for (lineno, line) in lines.enumerate() {
        let fields: Vec<&str> = line.split(',').map(str::trim).collect();
        let get = |i: usize| -> &str { fields.get(i).copied().unwrap_or("") };
        let raw = get(i_date).trim_matches('"');
        let dt = parse_csv_dt(raw, i_time.map(get))?;
        let num = |i: usize, name: &str| -> AppResult<f64> {
            get(i)
                .trim_matches('"')
                .parse::<f64>()
                .map_err(|_| AppError::Parse(format!("第 {} 行 {name} 不是数字", lineno + 2)))
        };
        let vol = get(i_vol)
            .trim_matches('"')
            .parse::<f64>()
            .map_err(|_| AppError::Parse(format!("第 {} 行 volume 不是数字", lineno + 2)))?;
        let oi = match i_oi {
            Some(i) if !get(i).is_empty() => get(i).parse::<i64>().unwrap_or(0),
            _ => 0,
        };
        out.push(Bar::new(
            id.clone(),
            // 归日走交易日历：18:00 起的夜盘属于次一交易日，凌晨 0~3 点属于前一夜盘。
            // 直接用 dt.date() 会把夜盘记到自然日，与实时落盘、缺口统计口径错开一天。
            calendar.trading_day_of(dt),
            dt,
            Price::from_f64(num(i_open, "open")?, tick),
            Price::from_f64(num(i_high, "high")?, tick),
            Price::from_f64(num(i_low, "low")?, tick),
            Price::from_f64(num(i_close, "close")?, tick),
            vol.round() as i64,
            oi,
        ));
    }
    out.sort_by_key(|b| b.dt);
    Ok(out)
}

fn parse_csv_dt(date_or_dt: &str, time: Option<&str>) -> AppResult<chrono::NaiveDateTime> {
    let raw = date_or_dt.trim_matches('"');
    if let Some(time) = time.map(|t| t.trim_matches('"')).filter(|t| !t.is_empty()) {
        if let Ok(d) = NaiveDate::parse_from_str(raw, "%Y-%m-%d") {
            if let Ok(t) = NaiveTime::parse_from_str(time, "%H:%M:%S") {
                return Ok(d.and_time(t));
            }
        }
    }
    for fmt in [
        "%Y-%m-%d %H:%M:%S",
        "%Y/%m/%d %H:%M:%S",
        "%Y-%m-%dT%H:%M:%S",
    ] {
        if let Ok(dt) = chrono::NaiveDateTime::parse_from_str(raw, fmt) {
            return Ok(dt);
        }
    }
    if let Ok(d) = NaiveDate::parse_from_str(raw, "%Y-%m-%d") {
        return Ok(d.and_hms_opt(15, 0, 0).expect("15:00 合法"));
    }
    if let Ok(d) = NaiveDate::parse_from_str(raw, "%Y/%m/%d") {
        return Ok(d.and_hms_opt(15, 0, 0).expect("15:00 合法"));
    }
    Err(AppError::Parse(format!("无法解析日期时间: {raw}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_night_bars_follow_trading_calendar() {
        // 周五 21:30 的分钟线属于下周一交易日；不能按自然日记到 11-13，
        // 否则导入的数据与实际交易日错开一天，缺口永远补不平。
        let csv = "datetime,open,high,low,close,volume,open_interest\n\
                   2026-11-13 21:30:00,3000,3010,2990,3005,10,100\n\
                   2026-11-16 09:00:00,3010,3020,3000,3015,10,100\n";
        let id: InstrumentId = "SHFE.rb".parse().unwrap();
        let cal = TradingCalendar::default();
        let bars = parse_bars_csv(csv, &id, 1.0, &cal).unwrap();
        let monday = NaiveDate::from_ymd_opt(2026, 11, 16).unwrap();
        assert_eq!(bars[0].trading_day, monday, "周五夜盘应归下周一");
        assert_eq!(bars[1].trading_day, monday, "日盘归当日");
    }
}
