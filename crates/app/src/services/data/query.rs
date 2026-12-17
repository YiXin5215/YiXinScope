//! K 线读取与周期合成：1m/1d 直接读盘，5m/15m/1h/1w/1M 实时合成。

use chrono::{Duration, NaiveDate};
use yixin_core::{Bar, InstrumentId};

use crate::dto::DataResponse;
use crate::error::{AppError, AppResult};

use super::{
    DataService, load_or_empty, load_tail_or_empty, no_data_error, parse_instrument,
    source_period_of,
};

impl DataService {
    pub fn describe(&self, id: &InstrumentId, period: &str) -> AppResult<DataResponse> {
        let coverage = self.store().coverage(id, period)?;
        Ok(DataResponse {
            dataset: format!("{id}/{period}"),
            bars: coverage.bar_count,
            first: coverage.first.map(|d| d.to_string()),
            last: coverage.last.map(|d| d.to_string()),
            missing_weekdays: coverage.missing_weekdays,
        })
    }

    /// 读取 K 线：1m/1d 直接读持久化数据，其余周期按需实时合成。
    ///
    /// `limit` 供行情页使用，只读取最近若干根并按年份倒序加载；回测传 `None` 按日期区间读取。
    pub fn bars_for(
        &self,
        instrument: &str,
        period: &str,
        from: Option<NaiveDate>,
        to: Option<NaiveDate>,
        limit: Option<usize>,
    ) -> AppResult<Vec<Bar>> {
        if let (Some(f), Some(t)) = (from, to) {
            if f > t {
                return Err(AppError::Invalid("起始日期不能晚于结束日期".into()));
            }
        }
        let id = parse_instrument(instrument)?;
        let period = period.trim();
        if id.is_continuous() {
            // 主连日线也可以像普通数据集一样落盘（新浪 RB0 导入），有目录就优先读取；
            // 没有主连目录时才用同品种具体合约拼接。
            let source = source_period_of(period)?;
            if !self.store().dir_for(&id, source).exists() {
                return self.continuous_bars(&id, period, from, to, limit);
            }
        }
        let store = self.store();

        if yixin_data::is_persisted_period(period) {
            let bars = match limit {
                // 行情页还需要最近一个交易日的完整数据来统计今开/最高/最低/成交量。
                Some(l) => {
                    let need = if period == "1m" {
                        l.max(2400)
                    } else {
                        l.max(250)
                    };
                    load_tail_or_empty(&store, &id, period, need)?
                }
                None => load_or_empty(&store, &id, period, from, to)?,
            };
            if bars.is_empty() {
                return Err(no_data_error(instrument, period));
            }
            return Ok(bars);
        }

        let (source_period, source) =
            if let Some(minutes) = yixin_data::period_minutes(period) {
                if minutes <= 1 {
                    return Err(AppError::Invalid(format!("不支持的周期 {period}")));
                }
                let source = match limit {
                    Some(l) => {
                        let need = l.saturating_mul(minutes as usize).max(2400);
                        load_tail_or_empty(&store, &id, "1m", need)?
                    }
                    None => load_or_empty(&store, &id, "1m", from, to)?,
                };
                ("1m", source)
            } else if period == "1w" || period == "1M" {
                let source = match limit {
                    Some(l) => {
                        let days = if period == "1w" { 7 } else { 31 };
                        let need = l.saturating_mul(days).saturating_add(60).max(300);
                        load_tail_or_empty(&store, &id, "1d", need)?
                    }
                    None => {
                        let pad = if period == "1w" { 45 } else { 70 };
                        let load_from = from.map(|d| d - Duration::days(pad));
                        load_or_empty(&store, &id, "1d", load_from, to)?
                    }
                };
                ("1d", source)
            } else {
                return Err(AppError::Invalid(format!("不支持的周期 {period}")));
            };

        if source.is_empty() {
            return Err(AppError::Config(format!(
                "{instrument} 缺少 {source_period} 数据，无法合成 {period}"
            )));
        }
        let mut out = if period == "1w" || period == "1M" {
            yixin_data::aggregate_daily_bars(&source, period)?
        } else {
            yixin_data::aggregate_bars(&source, period)?
        };
        if limit.is_none() {
            if let Some(f) = from {
                out.retain(|b| b.trading_day >= f);
            }
            if let Some(t) = to {
                out.retain(|b| b.trading_day <= t);
            }
        }
        if out.is_empty() {
            return Err(no_data_error(instrument, period));
        }
        Ok(out)
    }

    /// 行情页读取：只取最近 `limit` 根所需的数据尾段（合成周期会自动向前多取）。
    pub fn market_bars(&self, instrument: &str, period: &str, limit: usize) -> AppResult<Vec<Bar>> {
        self.bars_for(instrument, period, None, None, Some(limit.max(1)))
    }

    /// 扫描 `data/bars/<instrument>/<period>/`，返回 `instrument/period` 列表。
    pub fn datasets(&self) -> AppResult<Vec<String>> {
        let mut out = Vec::new();
        let bars_root = self.data_root.join("bars");
        if !bars_root.is_dir() {
            return Ok(out);
        }
        for inst in std::fs::read_dir(&bars_root)? {
            let inst = inst?;
            if !inst.path().is_dir() {
                continue;
            }
            let inst_name = inst.file_name().to_string_lossy().to_string();
            for period in std::fs::read_dir(inst.path())? {
                let period = period?;
                if period.path().is_dir() {
                    out.push(format!(
                        "{inst_name}/{}",
                        period.file_name().to_string_lossy()
                    ));
                }
            }
        }
        out.sort();
        Ok(out)
    }
}
