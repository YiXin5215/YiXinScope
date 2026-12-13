//! tick 数据：落盘根目录、采集统计与查询。

use chrono::NaiveDate;

use crate::dto::TickDayInfo;
use crate::error::{AppError, AppResult};

use super::DataService;

impl DataService {
    /// tick 数据根目录（`<数据目录>/ticks`）。
    pub fn tick_root(&self) -> std::path::PathBuf {
        self.data_root.join("ticks")
    }

    /// 实时 tick 采集统计：一个交易日、一个合约一行。
    pub fn tick_overview(&self) -> AppResult<Vec<TickDayInfo>> {
        let recorder = yixin_data::TickRecorder::new(self.tick_root());
        Ok(recorder
            .stats()?
            .into_iter()
            .map(|stat| TickDayInfo {
                day: stat.day.to_string(),
                instrument: stat.instrument,
                files: stat.files,
                ticks: stat.ticks,
                bytes: stat.bytes,
            })
            .collect())
    }

    /// 按交易日区间查询已落盘 tick（供 UI 复盘与回放前预览）。
    ///
    /// `instrument` 支持产品级前缀（`SHFE.rb` / `rb` 命中 `rb2601`）；
    /// `limit` 取尾部最近 N 条，0 或缺省表示不截断。
    pub fn query_ticks(
        &self,
        instrument: &str,
        from: Option<NaiveDate>,
        to: Option<NaiveDate>,
        limit: Option<usize>,
    ) -> AppResult<Vec<yixin_core::Tick>> {
        let sym = instrument
            .parse::<yixin_core::InstrumentId>()
            .map(|id| id.to_string())
            .unwrap_or_else(|_| instrument.trim().to_string());
        if sym.is_empty() {
            return Err(AppError::Invalid("合约不能为空".into()));
        }
        let recorder = yixin_data::TickRecorder::new(self.tick_root());
        let stats = recorder.stats()?;
        let matches = |name: &str| name == sym || name.starts_with(sym.as_str());
        let mut days: Vec<NaiveDate> = stats
            .iter()
            .filter(|s| matches(&s.instrument))
            .filter(|s| from.map(|f| s.day >= f).unwrap_or(true))
            .filter(|s| to.map(|t| s.day <= t).unwrap_or(true))
            .map(|s| s.day)
            .collect();
        days.sort();
        days.dedup();
        let mut out: Vec<yixin_core::Tick> = Vec::new();
        for day in days {
            let names: Vec<String> = stats
                .iter()
                .filter(|s| s.day == day && matches(&s.instrument))
                .map(|s| s.instrument.clone())
                .collect();
            for name in names {
                let id: yixin_core::InstrumentId = name
                    .parse()
                    .map_err(|_| AppError::Config(format!("合约符号非法: {name}")))?;
                out.extend(recorder.read_day(day, &id)?);
            }
        }
        out.sort_by(|a, b| {
            a.dt.cmp(&b.dt)
                .then_with(|| a.instrument.cmp(&b.instrument))
        });
        out.dedup_by(|a, b| a.dt == b.dt && a.instrument == b.instrument);
        if let Some(n) = limit.filter(|n| *n > 0) {
            let start = out.len().saturating_sub(n);
            out = out.split_off(start);
        }
        Ok(out)
    }
}
