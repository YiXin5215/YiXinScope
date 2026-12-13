//! 行情数据服务：导入、更新、清理与按周期读取。
//!
//! 按职责拆分为子模块，[`DataService`] 本体与共用私有助手保留在此：
//!
//! | 子模块 | 职责 |
//! | --- | --- |
//! | [`import`] | 模拟生成、CSV 导入、在线历史（新浪/东财）、合约清单 |
//! | [`export`] | 数据集导出（CSV / Parquet） |
//! | [`maintain`] | 质量体检、数据集删除与清理 |
//! | [`query`] | K 线读取与周期合成 |
//! | [`continuous`] | 主力连续拼接 |
//! | [`tick`] | tick 落盘统计与查询 |
//! | [`readiness`] | 数据就绪度预检 |
//! | [`audit`] | 区间审计、tick 覆盖率与可疑数据旁路清单 |
//! | [`hub`] | [`DataHub`] 全局数据中枢 |

mod audit;
mod continuous;
mod export;
mod hub;
mod import;
mod maintain;
mod query;
mod readiness;
mod tick;

pub use hub::DataHub;

use std::path::PathBuf;
use std::sync::Arc;

use chrono::NaiveDate;
use yixin_core::{Bar, InstrumentId, TradingCalendar};
use yixin_data::{BarStore, DataError, InstrumentSpecs};

use crate::config::{AppConfig, load_calendar};
use crate::error::{AppError, AppResult};
use crate::paths::AppPaths;

/* ------------------------------ 数据 ------------------------------ */

pub struct DataService {
    paths: AppPaths,
    data_root: PathBuf,
    specs: Arc<InstrumentSpecs>,
    calendar: TradingCalendar,
}

impl DataService {
    pub fn new(paths: AppPaths, config: &AppConfig, specs: Arc<InstrumentSpecs>) -> Self {
        let calendar = load_calendar(paths.calendar_file()).unwrap_or_default();
        let data_root = config.data_root(&paths);
        Self::with_parts(paths, data_root, specs, calendar)
    }

    /// 用已加载的路径/日历构造，避免每次请求重复读配置文件。
    pub fn with_parts(
        paths: AppPaths,
        data_root: PathBuf,
        specs: Arc<InstrumentSpecs>,
        calendar: TradingCalendar,
    ) -> Self {
        DataService {
            paths,
            data_root,
            specs,
            calendar,
        }
    }

    pub fn store(&self) -> BarStore {
        BarStore::new(self.data_root.clone())
    }

    pub fn paths(&self) -> &AppPaths {
        &self.paths
    }
}

/* --------------------------- 跨子模块共用助手 --------------------------- */

/// 本地入库周期 → 数据源周期（合成周期回落到 1m/1d）。
pub(super) fn source_period_of(period: &str) -> AppResult<&'static str> {
    match period {
        "1m" => Ok("1m"),
        "1d" => Ok("1d"),
        "1w" | "1M" => Ok("1d"),
        other => match yixin_data::period_minutes(other) {
            Some(minutes) if minutes > 1 => Ok("1m"),
            _ => Err(AppError::Invalid(format!("不支持的周期 {other}"))),
        },
    }
}

/// 读取持久化 K 线；目录不存在视为空，其余错误向上抛出。
pub(super) fn load_or_empty(
    store: &BarStore,
    instrument: &InstrumentId,
    period: &str,
    from: Option<NaiveDate>,
    to: Option<NaiveDate>,
) -> AppResult<Vec<Bar>> {
    match store.load_cached(instrument, period, from, to) {
        Ok(bars) => Ok(bars),
        Err(DataError::MissingDir(_)) => Ok(Vec::new()),
        Err(e) => Err(e.into()),
    }
}

pub(super) fn load_tail_or_empty(
    store: &BarStore,
    instrument: &InstrumentId,
    period: &str,
    max_bars: usize,
) -> AppResult<Vec<Bar>> {
    match store.load_last_cached(instrument, period, max_bars) {
        Ok(bars) => Ok(bars),
        Err(DataError::MissingDir(_)) => Ok(Vec::new()),
        Err(e) => Err(e.into()),
    }
}

pub(super) fn no_data_error(instrument: &str, period: &str) -> AppError {
    AppError::Config(format!(
        "{instrument} / {period} 没有数据，请先导入或生成 1m/1d 数据"
    ))
}

pub(super) fn parse_instrument(raw: &str) -> AppResult<InstrumentId> {
    raw.parse()
        .map_err(|e| AppError::Parse(format!("合约非法 {raw}: {e}")))
}

/// 按交易日区间保留 bar（两端均可省）；夜盘 bar 归属次一交易日，与缺口统计口径一致。
pub(super) fn retain_range(bars: &mut Vec<Bar>, start: Option<NaiveDate>, end: Option<NaiveDate>) {
    if let Some(s) = start {
        bars.retain(|b| b.trading_day >= s);
    }
    if let Some(e) = end {
        bars.retain(|b| b.trading_day <= e);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yixin_core::Price;
    use yixin_data::TickRecorder;

    #[test]
    fn validate_store_all_checks_every_dataset_and_skips_broken() {
        let tmp = tempfile::tempdir().unwrap();
        let service = DataService::new(
            AppPaths::new(tmp.path()),
            &AppConfig::default(),
            Arc::new(InstrumentSpecs::new()),
        );
        let id: InstrumentId = "SHFE.rb".parse().unwrap();
        let day = NaiveDate::from_ymd_opt(2026, 11, 12).unwrap();
        let mut bad = minute_bar(&id, day, 0);
        bad.high = Price(2990); // high < low，非法 OHLC
        service.store().append(&id, "1d", &[bad]).unwrap();

        // 损坏的 Parquet：读取失败，应计入 skipped 而不中断。
        let broken = service.store().dir_for(&id, "1m");
        std::fs::create_dir_all(&broken).unwrap();
        std::fs::write(broken.join("2026.parquet"), b"not-parquet").unwrap();

        let report = service.validate_store_all(None).unwrap();
        assert_eq!(report.checked, 1, "合法数据集应被校验");
        assert_eq!(report.skipped, 1, "损坏数据集应被跳过");
        assert_eq!(report.items.len(), 1);
        assert!(report.errors > 0, "非法 OHLC 应计为错误");
        assert_eq!(report.items[0].dataset, "SHFE.rb/1d");
        assert!(report.items[0].first_issue.is_some());

        // 空库返回空报告而非报错。
        let empty = DataService::new(
            AppPaths::new(tempfile::tempdir().unwrap().path()),
            &AppConfig::default(),
            Arc::new(InstrumentSpecs::new()),
        );
        let empty_report = empty.validate_store_all(None).unwrap();
        assert_eq!(empty_report.checked, 0);
        assert!(empty_report.items.is_empty());
    }

    #[test]
    fn dataset_infos_and_delete_roundtrip() {
        let tmp = tempfile::tempdir().unwrap();
        let service = DataService::new(
            AppPaths::new(tmp.path()),
            &AppConfig::default(),
            Arc::new(InstrumentSpecs::new()),
        );
        let id: InstrumentId = "SHFE.rb".parse().unwrap();
        let day = NaiveDate::from_ymd_opt(2026, 11, 12).unwrap();
        let bar = Bar::new(
            id.clone(),
            day,
            day.and_hms_opt(9, 0, 0).unwrap(),
            Price(3000),
            Price(3010),
            Price(2990),
            Price(3005),
            100,
            1_000,
        );
        service.store().append(&id, "1d", &[bar]).unwrap();

        let infos = service.dataset_infos().unwrap();
        assert_eq!(infos.len(), 1);
        assert_eq!(infos[0].dataset, "SHFE.rb/1d");
        assert_eq!(infos[0].bars, 1);
        assert!(infos[0].bytes > 0);
        assert!(infos[0].gaps.is_empty());

        let preview = service
            .delete_range("rb", "1d", Some(day), Some(day), true)
            .unwrap();
        assert_eq!(preview.bars_removed, 1);
        assert_eq!(service.dataset_infos().unwrap()[0].bars, 1);

        service.delete_dataset("rb", "1d").unwrap();
        assert!(service.dataset_infos().unwrap().is_empty());
    }

    #[test]
    fn clear_data_previews_then_wipes_bars_and_ticks() {
        let tmp = tempfile::tempdir().unwrap();
        let service = DataService::new(
            AppPaths::new(tmp.path()),
            &AppConfig::default(),
            Arc::new(InstrumentSpecs::new()),
        );
        let id: InstrumentId = "SHFE.rb".parse().unwrap();
        let day = NaiveDate::from_ymd_opt(2026, 11, 12).unwrap();
        service
            .store()
            .append(&id, "1d", &[minute_bar(&id, day, 0)])
            .unwrap();

        let mut rec = TickRecorder::new(service.tick_root());
        rec.push(yixin_core::Tick {
            instrument: id.clone(),
            trading_day: day,
            dt: day.and_hms_opt(9, 0, 0).unwrap(),
            last: Price(3000),
            open: Price(3000),
            high: Price(3001),
            low: Price(2999),
            pre_close: Price(3000),
            volume: 1,
            open_interest: 10,
            bid1: None,
            ask1: None,
            limit_up: None,
            limit_down: None,
            bids: Vec::new(),
            asks: Vec::new(),
        });
        rec.flush().unwrap();

        let preview = service.clear_data("all", true).unwrap();
        assert_eq!(preview.datasets, 1);
        assert_eq!(preview.bars, 1);
        assert_eq!(preview.tick_rows, 1);
        assert!(preview.dry_run && preview.bytes > 0);
        assert!(service.store().dir_for(&id, "1d").exists());
        assert!(service.tick_root().is_dir());

        let applied = service.clear_data("all", false).unwrap();
        assert_eq!(applied.bars, 1);
        assert_eq!(applied.tick_rows, 1);
        assert!(!service.store().dir_for(&id, "1d").exists());
        assert!(!service.tick_root().exists());
        assert!(service.dataset_infos().unwrap().is_empty());

        assert!(service.clear_data("bogus", true).is_err());
    }

    #[test]
    fn bars_for_synthesizes_derived_periods_in_memory() {
        let tmp = tempfile::tempdir().unwrap();
        let service = DataService::new(
            AppPaths::new(tmp.path()),
            &AppConfig::default(),
            Arc::new(InstrumentSpecs::new()),
        );
        let id: InstrumentId = "SHFE.rb".parse().unwrap();
        let day = NaiveDate::from_ymd_opt(2026, 11, 12).unwrap();
        let bars: Vec<Bar> = (0..10u32).map(|m| minute_bar(&id, day, m)).collect();
        service.store().append(&id, "1m", &bars).unwrap();

        let composed = service.bars_for("rb", "5m", None, None, None).unwrap();
        assert_eq!(composed.len(), 2);
        assert_eq!(composed[0].open, Price(3000));
        assert_eq!(composed[0].close, Price(3000));
        assert_eq!(composed[0].volume, 50);
        // 派生周期不落盘。
        assert!(!service.store().dir_for(&id, "5m").exists());

        let tail = service.market_bars("rb", "5m", 1).unwrap();
        assert_eq!(tail.len(), 2);
        assert_eq!(tail[1].volume, 50);
        assert!(service.bars_for("rb", "15m", None, None, Some(1)).is_ok());
        assert!(service.bars_for("ag", "5m", None, None, None).is_err());
    }

    fn minute_bar(id: &InstrumentId, day: NaiveDate, minute: u32) -> Bar {
        Bar::new(
            id.clone(),
            day,
            day.and_hms_opt(9, minute, 0).unwrap(),
            Price(3000),
            Price(3005),
            Price(2995),
            Price(3000),
            10,
            100,
        )
    }

    #[test]
    fn bars_for_synthesizes_weeks_from_daily() {
        let tmp = tempfile::tempdir().unwrap();
        let service = DataService::new(
            AppPaths::new(tmp.path()),
            &AppConfig::default(),
            Arc::new(InstrumentSpecs::new()),
        );
        let id: InstrumentId = "SHFE.rb".parse().unwrap();
        let days = [
            NaiveDate::from_ymd_opt(2026, 11, 9).unwrap(),
            NaiveDate::from_ymd_opt(2026, 11, 10).unwrap(),
            NaiveDate::from_ymd_opt(2026, 11, 16).unwrap(),
        ];
        let bars: Vec<Bar> = days.iter().map(|d| minute_bar(&id, *d, 0)).collect();
        service.store().append(&id, "1d", &bars).unwrap();

        let weeks = service.bars_for("rb", "1w", None, None, None).unwrap();
        assert_eq!(weeks.len(), 2);
        assert_eq!(weeks[0].trading_day, days[0]);
        assert_eq!(weeks[0].volume, 20);
        let months = service.bars_for("rb", "1M", None, None, None).unwrap();
        assert_eq!(months.len(), 1);
        assert_eq!(months[0].volume, 30);
    }

    #[test]
    fn readiness_reports_missing_tail_and_head() {
        let tmp = tempfile::tempdir().unwrap();
        let service = DataService::new(
            AppPaths::new(tmp.path()),
            &AppConfig::default(),
            Arc::new(InstrumentSpecs::new()),
        );
        let id: InstrumentId = "SHFE.rb".parse().unwrap();

        // 缺数据集：报告实际需要导入的落盘周期，并拒绝开工。
        let missing = service.readiness("rb", "5m", None, None).unwrap();
        assert!(!missing.exists);
        assert_eq!(missing.level, "error");
        assert_eq!(missing.source_period, "1m");
        assert!(
            service
                .ensure_ready(&["rb".into()], "5m", None, None)
                .is_err()
        );

        let days = [
            NaiveDate::from_ymd_opt(2026, 11, 12).unwrap(),
            NaiveDate::from_ymd_opt(2026, 11, 13).unwrap(),
            NaiveDate::from_ymd_opt(2026, 11, 16).unwrap(),
        ];
        let bars: Vec<Bar> = days.iter().map(|d| minute_bar(&id, *d, 0)).collect();
        service.store().append(&id, "1d", &bars).unwrap();

        // 请求区间被完整覆盖且无工作日缺口 → ok。
        let ok = service
            .readiness("rb", "1d", Some(days[0]), Some(days[2]))
            .unwrap();
        assert_eq!(ok.level, "ok");
        assert_eq!(ok.bars, 3);
        assert!(ok.covers_from && ok.covers_to);
        assert!(
            service
                .ensure_ready(&["rb".into()], "1d", Some(days[0]), Some(days[2]))
                .is_ok()
        );

        // 请求结束日晚于数据截止 → 可运行但提示补齐最新。
        let late = service
            .readiness(
                "rb",
                "1d",
                None,
                Some(NaiveDate::from_ymd_opt(2026, 11, 20).unwrap()),
            )
            .unwrap();
        assert_eq!(late.level, "warning");
        assert!(!late.covers_to);

        // 请求起点早于数据起点 → 前段样本缺失，直接拒绝。
        let early = service
            .readiness(
                "rb",
                "1d",
                Some(NaiveDate::from_ymd_opt(2026, 11, 1).unwrap()),
                None,
            )
            .unwrap();
        assert_eq!(early.level, "error");
        assert!(!early.covers_from);
        assert!(
            service
                .ensure_ready(
                    &["rb".into()],
                    "1d",
                    Some(NaiveDate::from_ymd_opt(2026, 11, 1).unwrap()),
                    None
                )
                .is_err()
        );
    }

    #[test]
    fn continuous_series_stitches_same_product_contracts() {
        let tmp = tempfile::tempdir().unwrap();
        let service = DataService::new(
            AppPaths::new(tmp.path()),
            &AppConfig::default(),
            Arc::new(InstrumentSpecs::new()),
        );
        let near: InstrumentId = "rb2601".parse().unwrap();
        let far: InstrumentId = "rb2605".parse().unwrap();
        let day = |d: u32| NaiveDate::from_ymd_opt(2026, 11, d).unwrap();
        let bar = |id: &InstrumentId, d: u32, px: i64, oi: i64| {
            Bar::new(
                id.clone(),
                day(d),
                day(d).and_hms_opt(9, 0, 0).unwrap(),
                Price(px),
                Price(px + 5),
                Price(px - 5),
                Price(px),
                10,
                oi,
            )
        };
        // 11-12 起远月持仓量连续超近月，按「连续 2 日确认」在 11-13 换月。
        service
            .store()
            .append(
                &near,
                "1d",
                &[
                    bar(&near, 10, 3000, 9000),
                    bar(&near, 11, 3010, 9000),
                    bar(&near, 12, 3020, 4000),
                    bar(&near, 13, 3030, 4000),
                ],
            )
            .unwrap();
        service
            .store()
            .append(
                &far,
                "1d",
                &[
                    bar(&far, 10, 3200, 1000),
                    bar(&far, 11, 3210, 1000),
                    bar(&far, 12, 3220, 8000),
                    bar(&far, 13, 3230, 8000),
                ],
            )
            .unwrap();

        // 主连目录不存在 → 自动拼接同品种具体合约。
        let bars = service.bars_for("rb", "1d", None, None, None).unwrap();
        assert_eq!(bars.len(), 4);
        assert_eq!(bars.last().unwrap().instrument, far);
        // 分钟级主连没有唯一口径，直接拒绝。
        assert!(service.bars_for("rb", "1m", None, None, None).is_err());

        // 主连就绪度：可运行，但必须提示换月口径。
        let report = service.readiness("rb", "1d", None, None).unwrap();
        assert_eq!(report.level, "warning");
        assert!(report.messages.iter().any(|m| m.contains("主连")));
    }

    #[test]
    fn tick_overview_counts_recorded_ticks() {
        let tmp = tempfile::tempdir().unwrap();
        let service = DataService::new(
            AppPaths::new(tmp.path()),
            &AppConfig::default(),
            Arc::new(InstrumentSpecs::new()),
        );
        let id: InstrumentId = "rb2601".parse().unwrap();
        let day = NaiveDate::from_ymd_opt(2026, 11, 13).unwrap();
        let tick = yixin_core::Tick {
            instrument: id.clone(),
            trading_day: day,
            dt: day.and_hms_opt(9, 0, 1).unwrap(),
            last: Price(3000),
            open: Price(3000),
            high: Price(3005),
            low: Price(2995),
            pre_close: Price(2990),
            volume: 10,
            open_interest: 100,
            bid1: Some(Price(2999)),
            ask1: Some(Price(3001)),
            limit_up: None,
            limit_down: None,
            bids: Vec::new(),
            asks: Vec::new(),
        };
        let mut recorder = yixin_data::TickRecorder::new(service.tick_root());
        recorder.push(tick);
        recorder.flush().unwrap();

        let rows = service.tick_overview().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].day, "2026-11-13");
        assert_eq!(rows[0].instrument, "SHFE.rb2601");
        assert_eq!(rows[0].ticks, 1);
        assert!(rows[0].bytes > 0);
    }

    #[test]
    fn cleanup_removes_legacy_period_dirs() {
        let tmp = tempfile::tempdir().unwrap();
        let service = DataService::new(
            AppPaths::new(tmp.path()),
            &AppConfig::default(),
            Arc::new(InstrumentSpecs::new()),
        );
        let id: InstrumentId = "SHFE.rb".parse().unwrap();
        let day = NaiveDate::from_ymd_opt(2026, 11, 12).unwrap();
        service
            .store()
            .append(&id, "1d", &[minute_bar(&id, day, 0)])
            .unwrap();
        let legacy = service.store().dir_for(&id, "30m");
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(legacy.join("2026.parquet"), b"legacy").unwrap();

        let removed = service.cleanup_legacy_periods().unwrap();
        assert_eq!(removed, vec!["SHFE.rb/30m".to_string()]);
        assert!(!legacy.exists());
        assert!(service.store().dir_for(&id, "1d").exists());
        assert!(service.cleanup_legacy_periods().unwrap().is_empty());
    }

    #[test]
    fn export_dataset_writes_csv_parquet_and_synthesized() {
        let tmp = tempfile::tempdir().unwrap();
        let service = DataService::new(
            AppPaths::new(tmp.path()),
            &AppConfig::default(),
            Arc::new(InstrumentSpecs::new()),
        );
        let id: InstrumentId = "SHFE.rb".parse().unwrap();
        let day = NaiveDate::from_ymd_opt(2026, 11, 12).unwrap();
        let bars: Vec<Bar> = (0..10u32).map(|m| minute_bar(&id, day, m)).collect();
        service.store().append(&id, "1m", &bars).unwrap();

        let csv = service
            .export_dataset("rb", "1m", "csv", None, None, None)
            .unwrap();
        assert_eq!(csv.bars, 10);
        assert!(csv.path.ends_with(".csv"));
        assert!(csv.bytes > 0);
        assert_eq!(csv.first.as_deref(), Some("2026-11-12 09:00"));
        let text = std::fs::read_to_string(&csv.path).unwrap();
        assert!(text.starts_with('\u{feff}'), "应带 UTF-8 BOM");
        assert!(text.contains("datetime,open,high,low,close,volume,open_interest"));

        // 导出的 CSV 表头与 import_csv 兼容，可直接回灌。
        let re = service
            .import_csv("rb", "1m", std::path::Path::new(&csv.path))
            .unwrap();
        assert_eq!(re.bars, 10);

        let pq = service
            .export_dataset("rb", "1m", "parquet", None, None, None)
            .unwrap();
        assert!(pq.path.ends_with(".parquet"));
        assert_eq!(pq.bars, 10);

        // 合成周期：1m → 5m 导出。
        let m5 = service
            .export_dataset("rb", "5m", "csv", None, None, None)
            .unwrap();
        assert_eq!(m5.bars, 2);
        assert!(m5.path.contains("5m"));

        // 非法格式报错。
        assert!(
            service
                .export_dataset("rb", "1m", "xlsx", None, None, None)
                .is_err()
        );
    }
}
