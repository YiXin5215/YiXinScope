//! 数据维护：质量体检、数据集删除与清理。

use chrono::NaiveDate;
use yixin_core::InstrumentId;
use yixin_data::{QualityReport, TickRecorder, validate_bars};

use crate::dto::{
    ClearReport, DatasetDetail, DatasetQualitySummary, DeleteReport, StoreQualityReport,
};
use crate::error::{AppError, AppResult};

use super::{DataService, parse_instrument};

/// 删除整棵目录树，带少量重试。
///
/// Windows 上刚落盘的 parquet 可能被外部进程（杀毒/索引服务）短暂持有句柄，
/// 此时 `remove_dir_all` 会报 `DirectoryNotEmpty`（code 145）。
fn remove_dir_all_retry(dir: &std::path::Path) -> std::io::Result<()> {
    let mut last = None;
    for attempt in 0..5u64 {
        match std::fs::remove_dir_all(dir) {
            Ok(()) => return Ok(()),
            Err(_) if !dir.exists() => return Ok(()),
            Err(e) => {
                last = Some(e);
                std::thread::sleep(std::time::Duration::from_millis(100 * (attempt + 1)));
            }
        }
    }
    Err(last.expect("至少尝试过一次删除"))
}

impl DataService {
    /// 数据质量体检：重复时间戳、OHLC 非法、涨跌停越界、成交量为零、缺失交易日等。
    pub fn quality(&self, instrument: &str, period: &str) -> AppResult<QualityReport> {
        let id: InstrumentId = instrument
            .parse()
            .map_err(|e| AppError::Parse(format!("合约非法 {instrument}: {e}")))?;
        let bars = self.store().load(&id, period, None, None)?;
        Ok(validate_bars(format!("{id}/{period}"), &bars))
    }

    /// 整库巡检：遍历所有已落盘数据集逐个校验，单个读取失败只跳过不中断。
    ///
    /// `limit` 可选截断数据集数量（大库上控制同步命令耗时）；结果按数据集名升序。
    pub fn validate_store_all(&self, limit: Option<usize>) -> AppResult<StoreQualityReport> {
        let mut datasets = self.datasets()?;
        if let Some(limit) = limit {
            datasets.truncate(limit);
        }
        let store = self.store();
        let mut report = StoreQualityReport::default();
        for dataset in datasets {
            let (instrument, period) = match dataset.split_once('/') {
                Some((i, p)) => (i, p),
                None => {
                    report.skipped += 1;
                    continue;
                }
            };
            let id: InstrumentId = match instrument.parse() {
                Ok(id) => id,
                Err(_) => {
                    report.skipped += 1;
                    continue;
                }
            };
            let bars = match store.load(&id, period, None, None) {
                Ok(bars) => bars,
                Err(e) => {
                    tracing::warn!(dataset = %dataset, error = %e, "整库巡检读取失败，已跳过");
                    report.skipped += 1;
                    continue;
                }
            };
            let quality = validate_bars(dataset.clone(), &bars);
            let errors = quality.error_count();
            let warnings = quality.warning_count();
            report.errors += errors;
            report.warnings += warnings;
            report.items.push(DatasetQualitySummary {
                dataset,
                bars: quality.rows,
                trading_days: quality.trading_days,
                ok: quality.ok,
                errors,
                warnings,
                first_issue: quality.issues.first().map(|i| i.detail.clone()),
            });
            report.checked += 1;
        }
        Ok(report)
    }

    /// 数据集详情列表：一次扫描完成覆盖统计、缺口与占用空间。
    pub fn dataset_infos(&self) -> AppResult<Vec<DatasetDetail>> {
        let catalog = yixin_data::DataCatalog::new(self.data_root.clone());
        Ok(catalog
            .scan()?
            .into_iter()
            .map(|ds| DatasetDetail {
                dataset: format!("{}/{}", ds.instrument, ds.period),
                instrument: ds.instrument,
                name: String::new(),
                period: ds.period.clone(),
                bars: ds.coverage.bar_count,
                trading_days: ds.coverage.trading_days,
                first: ds.coverage.first.map(|d| d.to_string()),
                last: ds.coverage.last.map(|d| d.to_string()),
                missing_weekdays: ds.coverage.missing_weekdays,
                gaps: ds.gaps,
                files: ds.files,
                bytes: ds.bytes,
                years: ds.years,
            })
            .collect())
    }

    /// 删除整个数据集。
    pub fn delete_dataset(&self, instrument: &str, period: &str) -> AppResult<DeleteReport> {
        let id = parse_instrument(instrument)?;
        Ok(self.store().delete_dataset(&id, period)?.into())
    }

    /// 按交易日区间删除；`dry_run` 只返回影响统计。
    pub fn delete_range(
        &self,
        instrument: &str,
        period: &str,
        from: Option<NaiveDate>,
        to: Option<NaiveDate>,
        dry_run: bool,
    ) -> AppResult<DeleteReport> {
        if let (Some(f), Some(t)) = (from, to) {
            if f > t {
                return Err(AppError::Invalid("起始日期不能晚于结束日期".into()));
            }
        }
        let id = parse_instrument(instrument)?;
        Ok(self
            .store()
            .delete_range(&id, period, from, to, dry_run)?
            .into())
    }

    /// 清空行情数据库：`scope` 取 `all` / `bars` / `ticks`，`dry_run` 只汇总影响。
    ///
    /// K 线逐个数据集删除并失效读缓存；tick 直接移除整棵落盘目录。
    /// 订单/持仓属于交易记录，不在清理范围内。
    pub fn clear_data(&self, scope: &str, dry_run: bool) -> AppResult<ClearReport> {
        let scope = scope.trim().to_ascii_lowercase();
        let scope = if scope.is_empty() {
            "all".to_string()
        } else {
            scope
        };
        let bars = matches!(scope.as_str(), "all" | "bars");
        let ticks = matches!(scope.as_str(), "all" | "ticks");
        if !bars && !ticks {
            return Err(AppError::Invalid(format!(
                "不支持的清理范围 {scope}（可选 all / bars / ticks）"
            )));
        }

        let mut report = ClearReport {
            scope: scope.clone(),
            dry_run,
            ..ClearReport::default()
        };
        if bars {
            let stat = self.store().clear_all(dry_run)?;
            report.datasets = stat.datasets;
            report.files += stat.files_removed;
            report.bars = stat.bars_removed;
            report.bytes += stat.bytes_freed;
        }
        if ticks {
            let recorder = TickRecorder::new(self.tick_root());
            let stats = recorder.stats()?;
            report.tick_rows = stats.iter().map(|s| s.ticks).sum();
            report.files += stats.iter().map(|s| s.files).sum::<usize>();
            report.bytes += stats.iter().map(|s| s.bytes).sum::<u64>();
            if !dry_run && self.tick_root().is_dir() {
                remove_dir_all_retry(&self.tick_root())?;
            }
        }
        if !dry_run {
            tracing::info!(
                scope = %scope,
                datasets = report.datasets,
                bars = report.bars,
                ticks = report.tick_rows,
                bytes = report.bytes,
                "行情数据已清空"
            );
        }
        Ok(report)
    }

    /// 删除 `data/bars` 下所有非 1m/1d 的历史周期目录，返回被清理的数据集。
    pub fn cleanup_legacy_periods(&self) -> AppResult<Vec<String>> {
        let root = self.data_root.join("bars");
        let mut removed = Vec::new();
        if !root.is_dir() {
            return Ok(removed);
        }
        for entry in std::fs::read_dir(&root)? {
            let instrument = entry?;
            if !instrument.path().is_dir() {
                continue;
            }
            let instrument_name = instrument.file_name().to_string_lossy().into_owned();
            let mut has_persisted = false;
            for period in std::fs::read_dir(instrument.path())? {
                let period = period?;
                if !period.path().is_dir() {
                    continue;
                }
                let name = period.file_name().to_string_lossy().into_owned();
                if yixin_data::is_persisted_period(&name) {
                    has_persisted = true;
                    continue;
                }
                std::fs::remove_dir_all(period.path())?;
                removed.push(format!("{instrument_name}/{name}"));
            }
            if !has_persisted {
                let _ = std::fs::remove_dir(instrument.path());
            }
        }
        Ok(removed)
    }
}
