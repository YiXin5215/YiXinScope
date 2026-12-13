//! Parquet Bar 读写。
//!
//! 目录结构：
//! ```text
//! data/bars/rb/1m/2023.parquet          ← 年度基文件（compaction 产物）
//! data/bars/rb/1m/2024.parquet
//! data/bars/rb/1m/part-20261112.parquet ← 单交易日增量 part 文件（append 写入）
//! ```
//! 追加写只重写「当日 part 文件」（几十~几百根，成本恒定），不再每次重写整个
//! 年度文件；part 数量达到阈值后自动 compaction 合并回年度文件。读取路径按
//! 「年度文件在前、part 在后」合并，同一时间点 part 文件覆盖年度文件。
//! 价格列存 tick 整数（`i64`），避免浮点压缩误差；交易日单独一列（`i32`，YYYYMMDD）。

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use arrow::array::{Array, Int32Array, Int64Array};
use arrow::datatypes::{DataType, Field, Schema};
use arrow::record_batch::RecordBatch;
use chrono::{DateTime, Datelike, NaiveDate, NaiveDateTime, Utc};
use fs4::fs_std::FileExt;
use parquet::arrow::ArrowWriter;
use parquet::arrow::ProjectionMask;
use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use parquet::basic::Compression;
use parquet::file::properties::WriterProperties;
use yixin_core::{InstrumentId, Price, from_ymd_i32, ymd_i32};

use crate::error::{DataError, Result};

/// part 文件数量达到该阈值时自动 compaction，控制合并读的文件数上界。
const COMPACT_THRESHOLD: usize = 8;

/// 跨进程写互斥：`append`/`compact`/`delete_*` 都是「读-合并-重写」，
/// 并发写同一批文件会互相覆盖（丢 K 线）。锁放在数据层，GUI/CLI 共用；
/// 同机多个进程（桌面端与 CLI/脚本同时写同一数据集）也必须互斥，
/// 因此用锁文件而不是进程内 mutex 实现。
struct WriteGuard {
    /// 持有锁文件句柄即持锁：Windows 下 LockFileEx 的锁随句柄关闭自动释放，
    /// Unix 下 flock 同理，无需显式 unlock。
    _file: File,
}

impl WriteGuard {
    /// 打开（或创建）数据集对应的锁文件并加排他锁。
    ///
    /// 锁文件固定放在 `<root>/.locks/` 下，必须与数据集目录分离：
    /// [`BarStore::delete_dataset`] 会删除整个数据集目录，而 Windows 不允许
    /// 删除已被其它句柄打开的文件。同一进程内不同句柄同样互斥，
    /// 进程内多线程并发也不会漏锁。
    fn acquire(root: &Path, instrument: &InstrumentId, period: &str) -> Result<Self> {
        std::fs::create_dir_all(root.join(".locks"))?;
        let file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock_path(root, instrument, period))?;
        file.lock_exclusive()?;
        Ok(WriteGuard { _file: file })
    }
}

/// 数据集对应的锁文件路径：`<root>/.locks/<symbol>_<period>.lock`。
///
/// 命名与数据集目录一致（`dir_for` 同样只用 symbol），保证一个数据集目录
/// 恰好对应一把锁。
fn lock_path(root: &Path, instrument: &InstrumentId, period: &str) -> PathBuf {
    root.join(".locks")
        .join(format!("{instrument}_{period}.lock"))
}

#[derive(Debug, Clone)]
pub struct BarStore {
    root: PathBuf,
}

impl BarStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        BarStore { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// `data/bars/<instrument>/<period>`
    pub fn dir_for(&self, instrument: &InstrumentId, period: &str) -> PathBuf {
        self.root
            .join("bars")
            .join(instrument.to_string())
            .join(period)
    }

    pub fn path_for(&self, instrument: &InstrumentId, period: &str, year: i32) -> PathBuf {
        self.dir_for(instrument, period)
            .join(format!("{year}.parquet"))
    }

    /// 追加写入：按交易日写入当日 part 文件，只重写涉及交易日的小文件。
    ///
    /// 只允许 1 分钟与日线落盘，其余周期在读取时由 [`crate::resample`] 实时合成。
    /// part 数量达到 [`COMPACT_THRESHOLD`] 时自动 compaction 合并回年度文件。
    pub fn append(&self, instrument: &InstrumentId, period: &str, bars: &[Bar]) -> Result<usize> {
        let _guard = WriteGuard::acquire(&self.root, instrument, period)?;
        if !crate::resample::is_persisted_period(period) {
            return Err(DataError::Schema(format!(
                "仅持久化 1m 与 1d 数据，{period} 请在读取时实时合成"
            )));
        }
        if bars.is_empty() {
            return Ok(0);
        }
        let dir = self.dir_for(instrument, period);
        let mut by_day: BTreeMap<NaiveDate, Vec<Bar>> = BTreeMap::new();
        for b in bars {
            by_day.entry(b.trading_day).or_default().push(b.clone());
        }
        let mut written = 0;
        for (day, new_bars) in by_day {
            let path = part_path(&dir, day);
            let mut merged: BTreeMap<NaiveDateTime, Bar> = BTreeMap::new();
            if path.exists() {
                for old in read_bars(&path, instrument)? {
                    merged.insert(old.dt, old);
                }
            }
            for b in new_bars {
                merged.insert(b.dt, b);
            }
            let all: Vec<Bar> = merged.into_values().collect();
            write_bars(&path, &all)?;
            written += all.len();
        }
        if part_files(&dir)?.len() >= COMPACT_THRESHOLD {
            self.compact_locked(instrument, period)?;
        }
        self.invalidate(instrument, period);
        Ok(written)
    }

    /// 把所有 part 文件合并进对应年度文件并删除 part 文件。
    ///
    /// 同一时间点 part 文件覆盖年度文件（与读取视图一致）。返回合并后的总根数。
    pub fn compact(&self, instrument: &InstrumentId, period: &str) -> Result<usize> {
        let _guard = WriteGuard::acquire(&self.root, instrument, period)?;
        self.compact_locked(instrument, period)
    }

    fn compact_locked(&self, instrument: &InstrumentId, period: &str) -> Result<usize> {
        let dir = self.dir_for(instrument, period);
        if !dir.exists() {
            return Ok(0);
        }
        let parts = part_files(&dir)?;
        if parts.is_empty() {
            return Ok(0);
        }
        let mut merged: BTreeMap<NaiveDateTime, Bar> = BTreeMap::new();
        for year in year_files(&dir)? {
            for b in read_bars(&self.path_for(instrument, period, year), instrument)? {
                merged.insert(b.dt, b);
            }
        }
        for (_, path) in &parts {
            for b in read_bars(path, instrument)? {
                merged.insert(b.dt, b);
            }
        }
        let total = merged.len();
        let mut by_year: BTreeMap<i32, Vec<Bar>> = BTreeMap::new();
        for b in merged.into_values() {
            by_year.entry(b.dt.year()).or_default().push(b);
        }
        for (year, bars) in by_year {
            write_bars(&self.path_for(instrument, period, year), &bars)?;
        }
        for (_, path) in parts {
            std::fs::remove_file(path)?;
        }
        self.invalidate(instrument, period);
        Ok(total)
    }

    /// 失效该数据集的读取缓存（写入/删除后调用）。
    fn invalidate(&self, instrument: &InstrumentId, period: &str) {
        crate::cache::invalidate(self, instrument, period);
    }

    /// 清空本数据根目录下的全部读取缓存（切换 data_dir 时调用）。
    pub fn clear_read_cache(&self) {
        crate::cache::clear_root(self);
    }

    /// 带缓存的区间读取：目录指纹未变时直接复用上次结果。
    pub fn load_cached(
        &self,
        instrument: &InstrumentId,
        period: &str,
        from: Option<NaiveDate>,
        to: Option<NaiveDate>,
    ) -> Result<Vec<Bar>> {
        crate::cache::load(self, instrument, period, from, to)
    }

    /// 带缓存的尾段读取（行情页 / 概览高频路径）。
    pub fn load_last_cached(
        &self,
        instrument: &InstrumentId,
        period: &str,
        max_bars: usize,
    ) -> Result<Vec<Bar>> {
        crate::cache::load_last(self, instrument, period, max_bars)
    }

    /// 带缓存的轻量索引：只读 dt / trading_day 两列，供列表页与就绪度复用。
    pub fn day_index_cached(&self, instrument: &InstrumentId, period: &str) -> Result<DayIndex> {
        crate::cache::day_index(self, instrument, period)
    }

    /// 读取某年份区间；`from`/`to` 为空表示不限。
    ///
    /// 年度文件与 part 文件按时间点去重合并，part 文件（更新）覆盖年度文件。
    pub fn load(
        &self,
        instrument: &InstrumentId,
        period: &str,
        from: Option<NaiveDate>,
        to: Option<NaiveDate>,
    ) -> Result<Vec<Bar>> {
        let dir = self.dir_for(instrument, period);
        if !dir.exists() {
            return Err(DataError::MissingDir(dir.display().to_string()));
        }
        let mut merged: BTreeMap<NaiveDateTime, Bar> = BTreeMap::new();
        for y in year_files(&dir)? {
            for b in read_bars(&self.path_for(instrument, period, y), instrument)? {
                merged.insert(b.dt, b);
            }
        }
        for (_, path) in part_files(&dir)? {
            for b in read_bars(&path, instrument)? {
                merged.insert(b.dt, b);
            }
        }
        let out: Vec<Bar> = merged
            .into_values()
            .filter(|b| from.is_none_or(|f| b.trading_day >= f))
            .filter(|b| to.is_none_or(|t| b.trading_day <= t))
            .collect();
        Ok(out)
    }

    /// 只读取最近 `max_bars` 根 K 线：从新到旧读取（part 文件先于年度文件），
    /// 同一时间点保留先读到的（更新的），凑够数量即停，避免把长历史全部载入内存。
    pub fn load_last(
        &self,
        instrument: &InstrumentId,
        period: &str,
        max_bars: usize,
    ) -> Result<Vec<Bar>> {
        let dir = self.dir_for(instrument, period);
        if !dir.exists() {
            return Err(DataError::MissingDir(dir.display().to_string()));
        }
        if max_bars == 0 {
            return Ok(Vec::new());
        }
        // 升序文件列表：年度文件在前、part 在后；倒序遍历即「从新到旧」。
        let mut files: Vec<PathBuf> = year_files(&dir)?
            .into_iter()
            .map(|y| self.path_for(instrument, period, y))
            .collect();
        files.extend(part_files(&dir)?.into_iter().map(|(_, p)| p));

        let mut out: BTreeMap<NaiveDateTime, Bar> = BTreeMap::new();
        for path in files.iter().rev() {
            for b in read_bars(path, instrument)? {
                out.entry(b.dt).or_insert(b);
            }
            if out.len() >= max_bars {
                break;
            }
        }
        let mut bars: Vec<Bar> = out.into_values().collect();
        if bars.len() > max_bars {
            bars.drain(..bars.len() - max_bars);
        }
        Ok(bars)
    }

    pub fn coverage(&self, instrument: &InstrumentId, period: &str) -> Result<Coverage> {
        Ok(self.day_index(instrument, period)?.coverage())
    }

    /// 轻量索引：只读取 `dt_ms`/`trading_day` 两列，用于列表页统计。
    ///
    /// 覆盖统计不需要 OHLC 与成交量，按列投影后内存占用与 IO 都随列数下降。
    /// 年度文件与 part 文件按时间点去重（part 覆盖年度），统计与读取视图一致。
    pub fn day_index(&self, instrument: &InstrumentId, period: &str) -> Result<DayIndex> {
        let dir = self.dir_for(instrument, period);
        if !dir.exists() {
            return Err(DataError::MissingDir(dir.display().to_string()));
        }
        let mut index = DayIndex::default();
        let mut seen: BTreeMap<NaiveDateTime, NaiveDate> = BTreeMap::new();
        let mut paths: Vec<PathBuf> = year_files(&dir)?
            .into_iter()
            .map(|y| self.path_for(instrument, period, y))
            .collect();
        paths.extend(part_files(&dir)?.into_iter().map(|(_, p)| p));
        for path in paths {
            index.bytes += std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            index.files += 1;
            for (dt, day) in read_index_pairs(&path)? {
                seen.insert(dt, day);
            }
        }
        index.bar_count = seen.len();
        for (dt, day) in &seen {
            index.days.insert(*day);
            index.first = Some(index.first.map_or(*dt, |f| f.min(*dt)));
            index.last = Some(index.last.map_or(*dt, |l| l.max(*dt)));
        }
        index.years = seen
            .keys()
            .map(|dt| dt.year())
            .collect::<BTreeSet<i32>>()
            .into_iter()
            .collect();
        Ok(index)
    }

    /// 删除整个数据集目录，返回删除统计。
    pub fn delete_dataset(&self, instrument: &InstrumentId, period: &str) -> Result<DeleteStat> {
        let _guard = WriteGuard::acquire(&self.root, instrument, period)?;
        let dir = self.dir_for(instrument, period);
        if !dir.exists() {
            return Err(DataError::MissingDir(dir.display().to_string()));
        }
        let mut stat = DeleteStat::default();
        for entry in std::fs::read_dir(&dir)? {
            let path = entry?.path();
            if path.extension().and_then(|e| e.to_str()) != Some("parquet") {
                continue;
            }
            stat.files_removed += 1;
            stat.bars_removed += file_num_rows(&path)?;
            stat.bytes_freed += std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        }
        std::fs::remove_dir_all(&dir)?;
        self.invalidate(instrument, period);
        Ok(stat)
    }

    /// 清空 `bars/` 下的全部数据集，返回删除统计；`dry_run` 只统计不删除。
    ///
    /// 逐个数据集加跨进程写锁后整体删目录；行数统计失败（文件损坏）按 0 处理，
    /// 保证坏数据也能被清掉。目录名解析不出合约的残留目录直接删除，不计入统计。
    pub fn clear_all(&self, dry_run: bool) -> Result<ClearStat> {
        let root = self.root.join("bars");
        let mut stat = ClearStat::default();
        if !root.is_dir() {
            return Ok(stat);
        }
        for entry in std::fs::read_dir(&root)? {
            let inst_dir = entry?.path();
            if !inst_dir.is_dir() {
                continue;
            }
            let Some(instrument) = inst_dir
                .file_name()
                .and_then(|s| s.to_str())
                .and_then(|s| s.parse::<InstrumentId>().ok())
            else {
                if !dry_run {
                    std::fs::remove_dir_all(&inst_dir)?;
                }
                continue;
            };
            for entry in std::fs::read_dir(&inst_dir)? {
                let period_dir = entry?.path();
                if !period_dir.is_dir() {
                    continue;
                }
                let period = period_dir
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or_default()
                    .to_string();
                // 预览与执行共用同一统计路径，避免两套口径。
                let _guard = if dry_run {
                    None
                } else {
                    Some(WriteGuard::acquire(&self.root, &instrument, &period)?)
                };
                for file in std::fs::read_dir(&period_dir)? {
                    let path = file?.path();
                    if path.extension().and_then(|e| e.to_str()) != Some("parquet") {
                        continue;
                    }
                    stat.files_removed += 1;
                    stat.bytes_freed += std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                    // 损坏的 parquet 不应阻断清空，只影响行数统计。
                    stat.bars_removed += file_num_rows(&path).unwrap_or(0);
                }
                stat.datasets += 1;
                if !dry_run {
                    std::fs::remove_dir_all(&period_dir)?;
                    self.invalidate(&instrument, &period);
                }
            }
            if !dry_run {
                // 合约目录已空时一并移除，避免列表里留下空壳。
                let _ = std::fs::remove_dir(&inst_dir);
            }
        }
        Ok(stat)
    }

    /// 按交易日区间删除数据；`from`/`to` 为空表示不限。
    ///
    /// `dry_run` 为 true 时只统计将被删除的数据，用于删除前预览。
    pub fn delete_range(
        &self,
        instrument: &InstrumentId,
        period: &str,
        from: Option<NaiveDate>,
        to: Option<NaiveDate>,
        dry_run: bool,
    ) -> Result<DeleteStat> {
        let _guard = WriteGuard::acquire(&self.root, instrument, period)?;
        let dir = self.dir_for(instrument, period);
        if !dir.exists() {
            return Err(DataError::MissingDir(dir.display().to_string()));
        }
        let in_range =
            |day: NaiveDate| from.is_none_or(|f| day >= f) && to.is_none_or(|t| day <= t);
        let mut stat = DeleteStat::default();

        if dry_run {
            // 预览基于合并视图（年度 + part 按时间点去重），与实际删除后的口径一致；
            // 释放字节数按删除行数占比折算。
            let bars = self.load(instrument, period, None, None)?;
            let total = bars.len();
            stat.bars_removed = bars.iter().filter(|b| in_range(b.trading_day)).count();
            let bytes = self.day_index(instrument, period)?.bytes;
            if total > 0 {
                stat.bytes_freed = bytes * stat.bars_removed as u64 / total as u64;
            }
            return Ok(stat);
        }
        // 先把 part 文件合并回年度文件，再按年删除。
        self.compact_locked(instrument, period)?;

        for year in year_files(&dir)? {
            let path = self.path_for(instrument, period, year);
            let year_start = NaiveDate::from_ymd_opt(year, 1, 1)
                .ok_or_else(|| DataError::Schema(format!("非法年份 {year}")))?;
            let year_end = NaiveDate::from_ymd_opt(year, 12, 31)
                .ok_or_else(|| DataError::Schema(format!("非法年份 {year}")))?;
            // 当年份完全落在删除区间外时直接跳过。
            if !(from.is_none_or(|f| f <= year_end) && to.is_none_or(|t| t >= year_start)) {
                continue;
            }
            let bytes = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            if from.is_none_or(|f| f <= year_start) && to.is_none_or(|t| t >= year_end) {
                let rows = file_num_rows(&path)?;
                if !dry_run {
                    std::fs::remove_file(&path)?;
                }
                stat.files_removed += 1;
                stat.bars_removed += rows;
                stat.bytes_freed += bytes;
                continue;
            }

            let bars = read_bars(&path, instrument)?;
            let total = bars.len();
            let kept: Vec<Bar> = bars
                .into_iter()
                .filter(|b| !in_range(b.trading_day))
                .collect();
            let removed = total - kept.len();
            if removed == 0 {
                continue;
            }
            stat.bars_removed += removed;
            if kept.is_empty() {
                // 整个年度文件都被删空。
                stat.bytes_freed += bytes;
                if !dry_run {
                    std::fs::remove_file(&path)?;
                }
                stat.files_removed += 1;
            } else {
                // 重写文件的大小时无法精确预估，按删除行数占比折算。
                if total > 0 {
                    stat.bytes_freed += (bytes as u128 * removed as u128 / total as u128) as u64;
                }
                if !dry_run {
                    write_bars(&path, &kept)?;
                }
                stat.files_rewritten += 1;
            }
        }
        // 数据被全部删除后顺手移除空目录，避免列表里留下 0 根 K 线的数据集。
        if !dry_run && year_files(&dir)?.is_empty() {
            let _ = std::fs::remove_dir(&dir);
        }
        if !dry_run {
            self.invalidate(instrument, period);
        }
        Ok(stat)
    }

    /// 导出：把任意一组 K 线写成单个 Parquet 文件，schema 与落盘文件一致。
    ///
    /// 供数据管理页导出使用；先用 [`Self::load`] 按区间合并读取，再整批写盘。
    pub fn export_parquet(&self, bars: &[Bar], path: &Path) -> Result<()> {
        write_bars(path, bars)
    }
}

/// 数据集轻量索引（只含时间维度的统计）。
#[derive(Debug, Clone, Default)]
pub struct DayIndex {
    pub bar_count: usize,
    pub days: BTreeSet<NaiveDate>,
    pub first: Option<NaiveDateTime>,
    pub last: Option<NaiveDateTime>,
    pub files: usize,
    pub years: Vec<i32>,
    pub bytes: u64,
}

impl DayIndex {
    pub fn coverage(&self) -> Coverage {
        Coverage::from_days(self.bar_count, &self.days, self.first, self.last)
    }

    /// 区间内连续缺失的工作日区间（不含周末，未扣节假日）。
    pub fn gaps(&self) -> Vec<Gap> {
        weekday_gaps(&self.days)
    }
}

/// 清空整个数据根目录的统计。
#[derive(Debug, Clone, Copy, Default)]
pub struct ClearStat {
    /// 被清理的数据集数量。
    pub datasets: usize,
    pub files_removed: usize,
    pub bars_removed: usize,
    pub bytes_freed: u64,
}

/// 删除操作统计；`dry_run` 时 `bytes_freed` 为折算后的估算值。
#[derive(Debug, Clone, Copy, Default, serde::Serialize, serde::Deserialize)]
pub struct DeleteStat {
    pub files_removed: usize,
    pub files_rewritten: usize,
    pub bars_removed: usize,
    pub bytes_freed: u64,
}

/// 一段连续缺失的工作日区间。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, ts_rs::TS)]
pub struct Gap {
    pub from: NaiveDate,
    pub to: NaiveDate,
    pub days: usize,
}

/// 数据覆盖情况。
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct Coverage {
    pub bar_count: usize,
    pub trading_days: usize,
    pub first: Option<NaiveDateTime>,
    pub last: Option<NaiveDateTime>,
    /// 区间内缺失的工作日数量（不含周末，未扣节假日）。
    pub missing_weekdays: usize,
}

impl Coverage {
    pub fn from_bars(bars: &[Bar]) -> Self {
        let days: BTreeSet<NaiveDate> = bars.iter().map(|b| b.trading_day).collect();
        let (first, last) = match (bars.first(), bars.last()) {
            (Some(f), Some(l)) => (Some(f.dt), Some(l.dt)),
            _ => (None, None),
        };
        Coverage::from_days(bars.len(), &days, first, last)
    }

    pub fn from_days(
        bar_count: usize,
        days: &BTreeSet<NaiveDate>,
        first: Option<NaiveDateTime>,
        last: Option<NaiveDateTime>,
    ) -> Self {
        Coverage {
            bar_count,
            trading_days: days.len(),
            first,
            last,
            missing_weekdays: weekday_gaps(days).iter().map(|g| g.days).sum(),
        }
    }
}

/// 计算 [`first, last`] 之间连续缺失的工作日区间。
fn weekday_gaps(days: &BTreeSet<NaiveDate>) -> Vec<Gap> {
    let (Some(&start), Some(&end)) = (days.iter().next(), days.iter().next_back()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut run: Option<(NaiveDate, NaiveDate, usize)> = None;
    let mut day = start;
    loop {
        let missing = !matches!(day.weekday(), chrono::Weekday::Sat | chrono::Weekday::Sun)
            && !days.contains(&day);
        if missing {
            run = Some(match run {
                Some((s, _, n)) => (s, day, n + 1),
                None => (day, day, 1),
            });
        } else if let Some((s, e, n)) = run.take() {
            out.push(Gap {
                from: s,
                to: e,
                days: n,
            });
        }
        if day >= end {
            break;
        }
        match day.succ_opt() {
            Some(next) => day = next,
            None => break,
        }
    }
    if let Some((s, e, n)) = run {
        out.push(Gap {
            from: s,
            to: e,
            days: n,
        });
    }
    out
}

/// 读取目录下的年份文件列表（升序），忽略非 `<year>.parquet` 文件。
fn year_files(dir: &Path) -> Result<Vec<i32>> {
    let mut years: Vec<i32> = std::fs::read_dir(dir)?
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            e.path()
                .file_stem()
                .and_then(|s| s.to_str())
                .and_then(|s| s.parse::<i32>().ok())
        })
        .collect();
    years.sort_unstable();
    Ok(years)
}

/// `append` 写入的增量 part 文件：`part-<YYYYMMDD>.parquet`，按交易日命名，
/// 持有该交易日（含夜盘归属）的全部已落盘 K 线。
fn part_path(dir: &Path, day: NaiveDate) -> PathBuf {
    dir.join(format!("part-{}.parquet", day.format("%Y%m%d")))
}

/// 列出目录下的 part 文件（按交易日升序），忽略命名不符的文件。
fn part_files(dir: &Path) -> Result<Vec<(NaiveDate, PathBuf)>> {
    let mut out: Vec<(NaiveDate, PathBuf)> = std::fs::read_dir(dir)?
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let path = e.path();
            let raw = path.file_stem()?.to_str()?.strip_prefix("part-")?;
            NaiveDate::parse_from_str(raw, "%Y%m%d")
                .ok()
                .map(|d| (d, path))
        })
        .collect();
    out.sort_by_key(|(d, _)| *d);
    Ok(out)
}

/// 只读 `dt_ms`/`trading_day` 两列（列投影），供轻量索引使用。
fn read_index_pairs(path: &Path) -> Result<Vec<(NaiveDateTime, NaiveDate)>> {
    let file = File::open(path)?;
    let builder = ParquetRecordBatchReaderBuilder::try_new(file)?;
    let mask = ProjectionMask::leaves(builder.parquet_schema(), [0, 1]);
    let reader = builder.with_projection(mask).build()?;
    let mut out = Vec::new();
    for batch in reader {
        let batch = batch?;
        let dt_col = col_i64(&batch, "dt_ms")?;
        let td_col = col_i32(&batch, "trading_day")?;
        for i in 0..batch.num_rows() {
            let dt = from_millis(dt_col.value(i))
                .ok_or_else(|| DataError::Schema(format!("非法时间戳 {}", dt_col.value(i))))?;
            let day = from_ymd_i32(td_col.value(i))
                .ok_or_else(|| DataError::Schema(format!("非法交易日 {}", td_col.value(i))))?;
            out.push((dt, day));
        }
    }
    Ok(out)
}

fn file_num_rows(path: &Path) -> Result<usize> {
    let file = File::open(path)?;
    let builder = ParquetRecordBatchReaderBuilder::try_new(file)?;
    Ok(builder.metadata().file_metadata().num_rows() as usize)
}

fn parquet_schema() -> Arc<Schema> {
    Arc::new(Schema::new(vec![
        Field::new("dt_ms", DataType::Int64, false),
        Field::new("trading_day", DataType::Int32, false),
        Field::new("open", DataType::Int64, false),
        Field::new("high", DataType::Int64, false),
        Field::new("low", DataType::Int64, false),
        Field::new("close", DataType::Int64, false),
        Field::new("volume", DataType::Int64, false),
        Field::new("open_interest", DataType::Int64, false),
        Field::new("limit_up", DataType::Int64, true),
        Field::new("limit_down", DataType::Int64, true),
    ]))
}

fn to_millis(dt: NaiveDateTime) -> i64 {
    DateTime::<Utc>::from_naive_utc_and_offset(dt, Utc).timestamp_millis()
}

fn from_millis(ms: i64) -> Option<NaiveDateTime> {
    DateTime::<Utc>::from_timestamp_millis(ms).map(|d| d.naive_utc())
}

pub(crate) fn write_bars(path: &Path, bars: &[Bar]) -> Result<()> {
    let started = Instant::now();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let schema = parquet_schema();
    let dt = Int64Array::from(bars.iter().map(|b| to_millis(b.dt)).collect::<Vec<_>>());
    let td = Int32Array::from(
        bars.iter()
            .map(|b| ymd_i32(b.trading_day))
            .collect::<Vec<_>>(),
    );
    let open = Int64Array::from(bars.iter().map(|b| b.open.ticks()).collect::<Vec<_>>());
    let high = Int64Array::from(bars.iter().map(|b| b.high.ticks()).collect::<Vec<_>>());
    let low = Int64Array::from(bars.iter().map(|b| b.low.ticks()).collect::<Vec<_>>());
    let close = Int64Array::from(bars.iter().map(|b| b.close.ticks()).collect::<Vec<_>>());
    let volume = Int64Array::from(bars.iter().map(|b| b.volume).collect::<Vec<_>>());
    let oi = Int64Array::from(bars.iter().map(|b| b.open_interest).collect::<Vec<_>>());
    let lu = Int64Array::from(
        bars.iter()
            .map(|b| b.limit_up.map(|p| p.ticks()))
            .collect::<Vec<_>>(),
    );
    let ld = Int64Array::from(
        bars.iter()
            .map(|b| b.limit_down.map(|p| p.ticks()))
            .collect::<Vec<_>>(),
    );

    let batch = RecordBatch::try_new(
        schema.clone(),
        vec![
            Arc::new(dt),
            Arc::new(td),
            Arc::new(open),
            Arc::new(high),
            Arc::new(low),
            Arc::new(close),
            Arc::new(volume),
            Arc::new(oi),
            Arc::new(lu),
            Arc::new(ld),
        ],
    )?;

    let props = WriterProperties::builder()
        .set_compression(Compression::SNAPPY)
        .build();
    // 先写临时文件再原子替换：读取方（行情页/回测）不会读到写了一半的 Parquet。
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    let written = (|| -> Result<()> {
        let file = File::create(&tmp)?;
        let mut writer = ArrowWriter::try_new(file, schema, Some(props))?;
        writer.write(&batch)?;
        writer.close()?;
        // rename 前先 fsync，断电后才不会留下空文件；Windows 需要写权限句柄。
        std::fs::OpenOptions::new()
            .write(true)
            .open(&tmp)?
            .sync_all()?;
        Ok(())
    })();
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    std::fs::rename(&tmp, path)?;
    if let Some(counters) = yixin_core::global_counters() {
        counters
            .record_parquet_write_us(started.elapsed().as_micros().min(u64::MAX as u128) as u64);
    }
    Ok(())
}

pub(crate) fn read_bars(path: &Path, instrument: &InstrumentId) -> Result<Vec<Bar>> {
    let file = File::open(path)?;
    let builder = ParquetRecordBatchReaderBuilder::try_new(file)?;
    let reader = builder.build()?;
    let mut out = Vec::new();
    for batch in reader {
        let batch = batch?;
        let dt_col = col_i64(&batch, "dt_ms")?;
        let td_col = col_i32(&batch, "trading_day")?;
        let open = col_i64(&batch, "open")?;
        let high = col_i64(&batch, "high")?;
        let low = col_i64(&batch, "low")?;
        let close = col_i64(&batch, "close")?;
        let volume = col_i64(&batch, "volume")?;
        let oi = col_i64(&batch, "open_interest")?;
        let lu = col_i64_opt(&batch, "limit_up")?;
        let ld = col_i64_opt(&batch, "limit_down")?;

        for i in 0..batch.num_rows() {
            let dt = from_millis(dt_col.value(i))
                .ok_or_else(|| DataError::Schema(format!("非法时间戳 {}", dt_col.value(i))))?;
            let trading_day = from_ymd_i32(td_col.value(i))
                .ok_or_else(|| DataError::Schema(format!("非法交易日 {}", td_col.value(i))))?;
            out.push(Bar {
                instrument: instrument.clone(),
                trading_day,
                dt,
                open: Price(open.value(i)),
                high: Price(high.value(i)),
                low: Price(low.value(i)),
                close: Price(close.value(i)),
                volume: volume.value(i),
                open_interest: oi.value(i),
                limit_up: lu.and_then(|a| (!a.is_null(i)).then(|| Price(a.value(i)))),
                limit_down: ld.and_then(|a| (!a.is_null(i)).then(|| Price(a.value(i)))),
            });
        }
    }
    Ok(out)
}

fn col_i64<'a>(batch: &'a RecordBatch, name: &str) -> Result<&'a Int64Array> {
    let idx = batch
        .schema()
        .index_of(name)
        .map_err(|_| DataError::Schema(format!("缺少列 {name}")))?;
    batch
        .column(idx)
        .as_any()
        .downcast_ref::<Int64Array>()
        .ok_or_else(|| DataError::Schema(format!("列 {name} 类型不是 Int64")))
}

fn col_i64_opt<'a>(batch: &'a RecordBatch, name: &str) -> Result<Option<&'a Int64Array>> {
    match batch.schema().index_of(name) {
        Ok(idx) => Ok(batch.column(idx).as_any().downcast_ref::<Int64Array>()),
        Err(_) => Ok(None),
    }
}

fn col_i32<'a>(batch: &'a RecordBatch, name: &str) -> Result<&'a Int32Array> {
    let idx = batch
        .schema()
        .index_of(name)
        .map_err(|_| DataError::Schema(format!("缺少列 {name}")))?;
    batch
        .column(idx)
        .as_any()
        .downcast_ref::<Int32Array>()
        .ok_or_else(|| DataError::Schema(format!("列 {name} 类型不是 Int32")))
}

use yixin_core::Bar;

#[cfg(test)]
mod tests {
    use super::*;
    use yixin_core::Bar;

    fn bar(instrument: &InstrumentId, day: u32, hour: u32, px: i64) -> Bar {
        let d = NaiveDate::from_ymd_opt(2026, 11, day).unwrap();
        Bar::new(
            instrument.clone(),
            d,
            d.and_hms_opt(hour, 0, 0).unwrap(),
            Price(px),
            Price(px + 5),
            Price(px - 5),
            Price(px + 2),
            1000,
            50_000,
        )
    }

    #[test]
    fn write_read_roundtrip_and_dedup() {
        let tmp = tempfile::tempdir().unwrap();
        let store = BarStore::new(tmp.path());
        let inst: InstrumentId = "SHFE.rb".parse().unwrap();
        let bars = vec![bar(&inst, 12, 9, 3000), bar(&inst, 12, 10, 3010)];
        assert_eq!(store.append(&inst, "1m", &bars).unwrap(), 2);
        // 重复时间点应覆盖而不是追加
        let bars2 = vec![bar(&inst, 12, 10, 3011), bar(&inst, 13, 9, 3020)];
        let n = store.append(&inst, "1m", &bars2).unwrap();
        assert_eq!(n, 3);
        let loaded = store.load(&inst, "1m", None, None).unwrap();
        assert_eq!(loaded.len(), 3);
        assert_eq!(loaded[1].close, Price(3013));
        assert_eq!(
            loaded[1].trading_day,
            NaiveDate::from_ymd_opt(2026, 11, 12).unwrap()
        );
    }

    #[test]
    fn load_range_filters_trading_day() {
        let tmp = tempfile::tempdir().unwrap();
        let store = BarStore::new(tmp.path());
        let inst: InstrumentId = "SHFE.rb".parse().unwrap();
        store
            .append(
                &inst,
                "1m",
                &[bar(&inst, 12, 9, 3000), bar(&inst, 13, 9, 3010)],
            )
            .unwrap();
        let from = NaiveDate::from_ymd_opt(2026, 11, 13).unwrap();
        let loaded = store.load(&inst, "1m", Some(from), None).unwrap();
        assert_eq!(loaded.len(), 1);
    }

    #[test]
    fn coverage_detects_missing_weekday() {
        let tmp = tempfile::tempdir().unwrap();
        let store = BarStore::new(tmp.path());
        let inst: InstrumentId = "SHFE.rb".parse().unwrap();
        // 2026-11-12 周四、11-16 周一：中间缺 11-13 周五
        store
            .append(
                &inst,
                "1m",
                &[bar(&inst, 12, 9, 3000), bar(&inst, 16, 9, 3020)],
            )
            .unwrap();
        let cov = store.coverage(&inst, "1m").unwrap();
        assert_eq!(cov.bar_count, 2);
        assert_eq!(cov.trading_days, 2);
        assert_eq!(cov.missing_weekdays, 1); // 缺 11-13 周五（周末不计）
    }

    #[test]
    fn missing_dir_is_reported() {
        let tmp = tempfile::tempdir().unwrap();
        let store = BarStore::new(tmp.path());
        let inst: InstrumentId = "SHFE.rb".parse().unwrap();
        assert!(matches!(
            store.load(&inst, "1m", None, None),
            Err(DataError::MissingDir(_))
        ));
    }

    #[test]
    fn day_index_reports_files_and_gaps() {
        let tmp = tempfile::tempdir().unwrap();
        let store = BarStore::new(tmp.path());
        let inst: InstrumentId = "SHFE.rb".parse().unwrap();
        store
            .append(
                &inst,
                "1m",
                &[
                    bar(&inst, 12, 9, 3000),
                    bar(&inst, 12, 10, 3010),
                    bar(&inst, 16, 9, 3020),
                ],
            )
            .unwrap();
        let index = store.day_index(&inst, "1m").unwrap();
        assert_eq!(index.bar_count, 3);
        // 两个交易日各写一个 part 文件。
        assert_eq!(index.files, 2);
        assert_eq!(index.years, vec![2026]);
        assert!(index.bytes > 0);
        let gaps = index.gaps();
        assert_eq!(gaps.len(), 1);
        assert_eq!(gaps[0].from, NaiveDate::from_ymd_opt(2026, 11, 13).unwrap());
        assert_eq!(gaps[0].to, NaiveDate::from_ymd_opt(2026, 11, 13).unwrap());
        assert_eq!(gaps[0].days, 1);
        assert_eq!(index.coverage().missing_weekdays, 1);
    }

    #[test]
    fn delete_range_dry_run_then_apply() {
        let tmp = tempfile::tempdir().unwrap();
        let store = BarStore::new(tmp.path());
        let inst: InstrumentId = "SHFE.rb".parse().unwrap();
        store
            .append(
                &inst,
                "1m",
                &[bar(&inst, 12, 9, 3000), bar(&inst, 13, 9, 3010)],
            )
            .unwrap();
        let from = NaiveDate::from_ymd_opt(2026, 11, 12).unwrap();
        let to = NaiveDate::from_ymd_opt(2026, 11, 12).unwrap();
        let preview = store
            .delete_range(&inst, "1m", Some(from), Some(to), true)
            .unwrap();
        assert_eq!(preview.bars_removed, 1);
        assert_eq!(store.load(&inst, "1m", None, None).unwrap().len(), 2);

        let applied = store
            .delete_range(&inst, "1m", Some(from), Some(to), false)
            .unwrap();
        assert_eq!(applied.bars_removed, 1);
        let left = store.load(&inst, "1m", None, None).unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(
            left[0].trading_day,
            NaiveDate::from_ymd_opt(2026, 11, 13).unwrap()
        );
    }

    #[test]
    fn clear_all_previews_then_removes_every_dataset() {
        let tmp = tempfile::tempdir().unwrap();
        let store = BarStore::new(tmp.path());
        let a: InstrumentId = "SHFE.rb".parse().unwrap();
        let b: InstrumentId = "DCE.m".parse().unwrap();
        store.append(&a, "1m", &[bar(&a, 12, 9, 3000)]).unwrap();
        store.append(&a, "1d", &[bar(&a, 12, 9, 3000)]).unwrap();
        store.append(&b, "1d", &[bar(&b, 12, 9, 2000)]).unwrap();

        let preview = store.clear_all(true).unwrap();
        assert_eq!(preview.datasets, 3);
        assert_eq!(preview.bars_removed, 3);
        assert!(preview.bytes_freed > 0);
        assert!(store.dir_for(&a, "1m").exists(), "预览不应删除文件");

        let applied = store.clear_all(false).unwrap();
        assert_eq!(applied.datasets, 3);
        assert_eq!(applied.bars_removed, 3);
        assert!(!store.dir_for(&a, "1m").exists());
        assert!(!store.dir_for(&b, "1d").exists());
        // 根目录保留，后续导入可直接重建。
        assert!(store.root().join("bars").is_dir());
        assert_eq!(store.clear_all(true).unwrap().datasets, 0);
    }

    #[test]
    fn append_rejects_derived_periods() {
        let tmp = tempfile::tempdir().unwrap();
        let store = BarStore::new(tmp.path());
        let inst: InstrumentId = "SHFE.rb".parse().unwrap();
        assert!(
            store
                .append(&inst, "5m", &[bar(&inst, 12, 9, 3000)])
                .is_err()
        );
        assert!(
            store
                .append(&inst, "1w", &[bar(&inst, 12, 9, 3000)])
                .is_err()
        );
        assert!(
            store
                .append(&inst, "1m", &[bar(&inst, 12, 9, 3000)])
                .is_ok()
        );
    }

    #[test]
    fn append_auto_compacts_parts_into_year_file() {
        let tmp = tempfile::tempdir().unwrap();
        let store = BarStore::new(tmp.path());
        let inst: InstrumentId = "SHFE.rb".parse().unwrap();
        // 逐日追加 16 个交易日，两轮 compaction 后 part 应被合并回年度文件。
        for day in 1..=16u32 {
            store
                .append(&inst, "1m", &[bar(&inst, day, 9, 3000 + day as i64)])
                .unwrap();
        }
        let dir = store.dir_for(&inst, "1m");
        let parts = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.path()
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .is_some_and(|s| s.starts_with("part-"))
            })
            .count();
        assert_eq!(parts, 0, "达到阈值后应自动 compaction");
        assert!(store.path_for(&inst, "1m", 2026).exists());
        let loaded = store.load(&inst, "1m", None, None).unwrap();
        assert_eq!(loaded.len(), 16);
        assert_eq!(loaded.first().unwrap().close, Price(3003));
    }

    #[test]
    fn part_overrides_base_on_same_timestamp() {
        let tmp = tempfile::tempdir().unwrap();
        let store = BarStore::new(tmp.path());
        let inst: InstrumentId = "SHFE.rb".parse().unwrap();
        // 先落盘并 compaction 进年度文件，再对同一交易日追加修正值。
        store
            .append(&inst, "1m", &[bar(&inst, 12, 9, 3000)])
            .unwrap();
        store.compact(&inst, "1m").unwrap();
        store
            .append(&inst, "1m", &[bar(&inst, 12, 9, 3100)])
            .unwrap();
        let loaded = store.load(&inst, "1m", None, None).unwrap();
        assert_eq!(loaded.len(), 1, "同一时间点不得重复");
        assert_eq!(loaded[0].close, Price(3102), "part 应覆盖年度文件旧值");
        let last = store.load_last(&inst, "1m", 10).unwrap();
        assert_eq!(last.len(), 1);
        assert_eq!(last[0].close, Price(3102));
        assert_eq!(store.coverage(&inst, "1m").unwrap().bar_count, 1);
    }

    #[test]
    fn load_last_merges_parts_with_base() {
        let tmp = tempfile::tempdir().unwrap();
        let store = BarStore::new(tmp.path());
        let inst: InstrumentId = "SHFE.rb".parse().unwrap();
        // day12 进年度文件，day13 留在 part 文件；load_last 应跨文件按时间取最近。
        store
            .append(
                &inst,
                "1m",
                &[bar(&inst, 12, 9, 3000), bar(&inst, 12, 10, 3010)],
            )
            .unwrap();
        store.compact(&inst, "1m").unwrap();
        store
            .append(&inst, "1m", &[bar(&inst, 13, 9, 3020)])
            .unwrap();
        let last2 = store.load_last(&inst, "1m", 2).unwrap();
        assert_eq!(last2.len(), 2);
        assert_eq!(last2[0].close, Price(3012));
        assert_eq!(last2[1].close, Price(3022));
    }

    #[test]
    fn append_across_year_boundary_dedups_and_compacts() {
        let tmp = tempfile::tempdir().unwrap();
        let store = BarStore::new(tmp.path());
        let inst: InstrumentId = "SHFE.rb".parse().unwrap();
        let d2026 = NaiveDate::from_ymd_opt(2026, 12, 31).unwrap();
        let d2027 = NaiveDate::from_ymd_opt(2027, 1, 4).unwrap();
        let mk = |tday: NaiveDate, dt_day: NaiveDate, hour: u32, px: i64| {
            Bar::new(
                inst.clone(),
                tday,
                dt_day.and_hms_opt(hour, 0, 0).unwrap(),
                Price(px),
                Price(px + 5),
                Price(px - 5),
                Price(px + 2),
                1000,
                50_000,
            )
        };
        // 2026 年末两根 + 2027 年初两根，compaction 后各归各的年度文件。
        let bars = vec![
            mk(d2026, d2026, 9, 3000),
            mk(d2026, d2026, 10, 3010),
            mk(d2027, d2027, 9, 3100),
            mk(d2027, d2027, 10, 3110),
        ];
        assert_eq!(store.append(&inst, "1m", &bars).unwrap(), 4);
        store.compact(&inst, "1m").unwrap();
        assert!(store.path_for(&inst, "1m", 2026).exists());
        assert!(store.path_for(&inst, "1m", 2027).exists());

        // 跨年重复追加同一时间点：应覆盖 2026 的旧值而不是重复。
        store
            .append(&inst, "1m", &[mk(d2026, d2026, 10, 3900)])
            .unwrap();
        let loaded = store.load(&inst, "1m", None, None).unwrap();
        assert_eq!(loaded.len(), 4, "跨年不得重复");
        assert_eq!(loaded[1].close, Price(3902), "新 part 应覆盖年度文件旧值");
        assert!(loaded[1].dt < loaded[2].dt, "读取仍应跨年按时间有序");
    }

    #[test]
    fn night_session_bars_span_years_correctly() {
        let tmp = tempfile::tempdir().unwrap();
        let store = BarStore::new(tmp.path());
        let inst: InstrumentId = "SHFE.rb".parse().unwrap();
        // 跨年夜盘：trading_day 是 2027-01-02，但 dt 分属 2026-12-31 与 2027-01-01。
        let trading_day = NaiveDate::from_ymd_opt(2027, 1, 2).unwrap();
        let mk = |dt_day: NaiveDate, hour: u32, px: i64| {
            Bar::new(
                inst.clone(),
                trading_day,
                dt_day.and_hms_opt(hour, 0, 0).unwrap(),
                Price(px),
                Price(px + 5),
                Price(px - 5),
                Price(px + 2),
                1000,
                50_000,
            )
        };
        let bars = vec![
            mk(NaiveDate::from_ymd_opt(2026, 12, 31).unwrap(), 21, 3000),
            mk(NaiveDate::from_ymd_opt(2027, 1, 1).unwrap(), 1, 3010),
        ];
        assert_eq!(store.append(&inst, "1m", &bars).unwrap(), 2);
        // 两个 dt 年度不同的 bar 同属一个交易日，compaction 应按 dt 年度拆文件。
        store.compact(&inst, "1m").unwrap();
        assert!(store.path_for(&inst, "1m", 2026).exists());
        assert!(store.path_for(&inst, "1m", 2027).exists());
        let loaded = store.load(&inst, "1m", None, None).unwrap();
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].trading_day, trading_day);
        assert_eq!(
            loaded[0].dt,
            NaiveDate::from_ymd_opt(2026, 12, 31)
                .unwrap()
                .and_hms_opt(21, 0, 0)
                .unwrap()
        );
        assert_eq!(
            loaded[1].dt,
            NaiveDate::from_ymd_opt(2027, 1, 1)
                .unwrap()
                .and_hms_opt(1, 0, 0)
                .unwrap()
        );
    }

    #[test]
    fn load_last_crosses_year_boundary() {
        let tmp = tempfile::tempdir().unwrap();
        let store = BarStore::new(tmp.path());
        let inst: InstrumentId = "SHFE.rb".parse().unwrap();
        // 2026 年数据进年度文件，2027 年数据留在 part；load_last 应跨文件取最近。
        let d2026 = NaiveDate::from_ymd_opt(2026, 12, 30).unwrap();
        let d2027 = NaiveDate::from_ymd_opt(2027, 1, 4).unwrap();
        let mk = |tday: NaiveDate, hour: u32, px: i64| {
            Bar::new(
                inst.clone(),
                tday,
                tday.and_hms_opt(hour, 0, 0).unwrap(),
                Price(px),
                Price(px + 5),
                Price(px - 5),
                Price(px + 2),
                1000,
                50_000,
            )
        };
        store
            .append(&inst, "1m", &[mk(d2026, 9, 3000), mk(d2026, 10, 3010)])
            .unwrap();
        store.compact(&inst, "1m").unwrap();
        store.append(&inst, "1m", &[mk(d2027, 9, 3100)]).unwrap();
        let last = store.load_last(&inst, "1m", 3).unwrap();
        assert_eq!(last.len(), 3, "跨年也应凑齐全部 K 线");
        assert_eq!(last[0].close, Price(3002));
        assert_eq!(last[1].close, Price(3012));
        assert_eq!(last[2].close, Price(3102));
    }

    #[test]
    fn load_last_returns_newest_bars() {
        let tmp = tempfile::tempdir().unwrap();
        let store = BarStore::new(tmp.path());
        let inst: InstrumentId = "SHFE.rb".parse().unwrap();
        store
            .append(
                &inst,
                "1m",
                &[
                    bar(&inst, 12, 9, 3000),
                    bar(&inst, 12, 10, 3010),
                    bar(&inst, 12, 11, 3020),
                ],
            )
            .unwrap();
        let tail = store.load_last(&inst, "1m", 2).unwrap();
        assert_eq!(tail.len(), 2);
        let day = NaiveDate::from_ymd_opt(2026, 11, 12).unwrap();
        assert_eq!(tail[0].dt, day.and_hms_opt(10, 0, 0).unwrap());
        assert_eq!(tail[1].dt, day.and_hms_opt(11, 0, 0).unwrap());
    }

    #[test]
    fn delete_dataset_removes_all_files() {
        let tmp = tempfile::tempdir().unwrap();
        let store = BarStore::new(tmp.path());
        let inst: InstrumentId = "SHFE.rb".parse().unwrap();
        store
            .append(&inst, "1m", &[bar(&inst, 12, 9, 3000)])
            .unwrap();
        let stat = store.delete_dataset(&inst, "1m").unwrap();
        assert_eq!(stat.files_removed, 1);
        assert_eq!(stat.bars_removed, 1);
        assert!(matches!(
            store.load(&inst, "1m", None, None),
            Err(DataError::MissingDir(_))
        ));
    }

    /// 跨进程写锁的进程内兜底：同一数据集的第二把句柄必须拿不到排他锁。
    #[test]
    fn write_lock_is_exclusive_across_handles() {
        let tmp = tempfile::tempdir().unwrap();
        let inst: InstrumentId = "SHFE.rb".parse().unwrap();
        let guard = WriteGuard::acquire(tmp.path(), &inst, "1m").unwrap();
        let second = File::options()
            .read(true)
            .write(true)
            .create(true)
            .open(lock_path(tmp.path(), &inst, "1m"))
            .unwrap();
        // fs4 的 try_lock_exclusive：争用失败返回 Err（WouldBlock），成功返回 Ok(())。
        assert!(
            second.try_lock_exclusive().is_err(),
            "第二把句柄不应获得排他锁"
        );
        drop(guard);
        // 锁随句柄释放后，第二把句柄应能立即获得锁。
        assert!(second.lock_exclusive().is_ok());
    }
}
