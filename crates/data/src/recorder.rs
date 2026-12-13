//! 实时 tick 落库。
//!
//! CTP 回调线程只做「拷贝 + push」，由调用方每 500ms [`TickRecorder::flush`]
//! 批量写 Parquet；收市后 [`TickRecorder::compact`] 合并小文件。
//! 绝不每条 tick 一次 fsync。

use std::collections::BTreeMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use arrow::array::{Array, ArrayRef, Int32Array, Int64Array, ListArray, StructArray};
use arrow::buffer::{OffsetBuffer, ScalarBuffer};
use arrow::datatypes::{DataType, Field, Fields, Schema};
use arrow::record_batch::RecordBatch;
use chrono::{DateTime, NaiveDate, NaiveDateTime, Utc};
use fs4::fs_std::FileExt;
use parquet::arrow::ArrowWriter;
use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use parquet::basic::Compression;
use parquet::file::properties::WriterProperties;
use yixin_core::{InstrumentId, Price, Tick, from_ymd_i32, ymd_i32};

use crate::error::{DataError, Result};

/// 默认落库节流间隔。
pub const DEFAULT_FLUSH_INTERVAL: Duration = Duration::from_millis(500);

/// 跨进程写互斥：`flush`/`compact` 都是「读-合并-重写」，桌面端与 CLI/脚本
/// 同时写同一批 tick 文件会互相覆盖（丢 tick）。镜像 [`crate::store::BarStore`]
/// 的锁模式：锁文件固定放在 `<root>/.locks/` 下，与数据集目录分离——
/// `compact` 会清空 instrument 子目录内容，Windows 不允许删除已被其它
/// 句柄打开的文件。
struct WriteGuard {
    /// 持有锁文件句柄即持锁：锁随句柄关闭自动释放，无需显式 unlock。
    _file: File,
}

impl WriteGuard {
    /// 打开（或创建）`<day>_<instrument>` 对应的锁文件并加排他锁。
    fn acquire(root: &Path, day: NaiveDate, instrument: &InstrumentId) -> Result<Self> {
        std::fs::create_dir_all(root.join(".locks"))?;
        let file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock_path(root, day, instrument))?;
        file.lock_exclusive()?;
        Ok(WriteGuard { _file: file })
    }
}

/// 锁文件路径：`<root>/.locks/<YYYYMMDD>_<instrument>.lock`。
fn lock_path(root: &Path, day: NaiveDate, instrument: &InstrumentId) -> PathBuf {
    root.join(".locks")
        .join(format!("{}_{}.lock", ymd_i32(day), instrument))
}

/// 单交易日、单合约的 tick 采集统计（只读 Parquet 元数据，不解析行）。
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TickDayStat {
    pub day: NaiveDate,
    pub instrument: String,
    pub files: usize,
    pub ticks: usize,
    pub bytes: u64,
}

#[derive(Debug)]
pub struct TickRecorder {
    root: PathBuf,
    buffer: Vec<Tick>,
    seq: u64,
    last_flush: Instant,
}

impl TickRecorder {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        TickRecorder {
            root: root.into(),
            buffer: Vec::with_capacity(4096),
            seq: 0,
            last_flush: Instant::now(),
        }
    }

    pub fn buffered(&self) -> usize {
        self.buffer.len()
    }

    /// tick 根目录（`data/ticks`）。
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// 全部已落盘 tick 的按 (交易日, 合约) 聚合统计。
    pub fn stats(&self) -> Result<Vec<TickDayStat>> {
        if !self.root.is_dir() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        for entry in std::fs::read_dir(&self.root)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            let Ok(day) = NaiveDate::parse_from_str(&name, "%Y%m%d") else {
                continue;
            };
            out.extend(day_stats_in(&entry.path(), day)?);
        }
        out.sort_by(|a, b| (a.day, &a.instrument).cmp(&(b.day, &b.instrument)));
        Ok(out)
    }

    /// 某交易日的按合约统计。
    pub fn day_stats(&self, day: NaiveDate) -> Result<Vec<TickDayStat>> {
        let dir = self.root.join(format!("{}", ymd_i32(day)));
        if !dir.is_dir() {
            return Ok(Vec::new());
        }
        day_stats_in(&dir, day)
    }

    pub fn push(&mut self, tick: Tick) {
        self.buffer.push(tick);
    }

    /// 丢弃尚未落盘的缓冲（清空数据库时调用，避免旧缓冲在清空后又写回磁盘）。
    /// 返回被丢弃的 tick 条数。
    pub fn clear_buffered(&mut self) -> usize {
        let dropped = self.buffer.len();
        self.buffer.clear();
        dropped
    }

    /// 距上次落盘是否已超过间隔。
    pub fn due(&self) -> bool {
        self.last_flush.elapsed() >= DEFAULT_FLUSH_INTERVAL
    }

    /// 到期才 flush；返回写入条数。
    pub fn flush_if_due(&mut self) -> Result<usize> {
        if self.due() { self.flush() } else { Ok(0) }
    }

    /// 把缓冲区按 (交易日, 合约) 分组写小文件。
    pub fn flush(&mut self) -> Result<usize> {
        if self.buffer.is_empty() {
            return Ok(0);
        }
        let mut groups: BTreeMap<(NaiveDate, InstrumentId), Vec<Tick>> = BTreeMap::new();
        for t in self.buffer.drain(..) {
            groups
                .entry((t.trading_day, t.instrument.clone()))
                .or_default()
                .push(t);
        }
        let mut written = 0;
        for ((day, instrument), mut ticks) in groups {
            // 逐 (交易日, 合约) 分组持锁即放：与 compact 的锁路径一致，避免嵌套重入。
            let _guard = WriteGuard::acquire(&self.root, day, &instrument)?;
            ticks.sort_by_key(|t| t.dt);
            self.seq += 1;
            let dir = self
                .root
                .join(format!("{}", ymd_i32(day)))
                .join(instrument.to_string());
            std::fs::create_dir_all(&dir)?;
            let path = dir.join(format!("{:012}.parquet", self.seq));
            write_ticks(&path, &ticks)?;
            written += ticks.len();
        }
        self.last_flush = Instant::now();
        Ok(written)
    }

    /// 合并某交易日的所有小文件。
    pub fn compact(&self, day: NaiveDate) -> Result<usize> {
        let day_dir = self.root.join(format!("{}", ymd_i32(day)));
        if !day_dir.exists() {
            return Ok(0);
        }
        let mut total = 0;
        for entry in std::fs::read_dir(&day_dir)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let inst = entry.file_name().to_string_lossy().to_string();
            let instrument: InstrumentId = match inst.parse() {
                Ok(v) => v,
                Err(_) => continue,
            };
            let mut ticks = read_all_in_dir(&entry.path(), &instrument)?;
            if ticks.is_empty() {
                continue;
            }
            // 与 flush 同一把 (交易日, 合约) 锁：合并期间阻塞实时落库，防覆盖。
            let _guard = WriteGuard::acquire(&self.root, day, &instrument)?;
            ticks.sort_by_key(|t| t.dt);
            ticks.dedup_by_key(|t| (t.dt, t.instrument.clone()));
            let merged = day_dir.join(format!("{}.parquet", instrument));
            write_ticks(&merged, &ticks)?;
            for f in std::fs::read_dir(entry.path())? {
                let f = f?;
                if f.file_type()?.is_file() {
                    std::fs::remove_file(f.path())?;
                }
            }
            total += ticks.len();
        }
        Ok(total)
    }

    /// 读取某日某合约（合并文件 + 尚未合并的小文件）。
    pub fn read_day(&self, day: NaiveDate, instrument: &InstrumentId) -> Result<Vec<Tick>> {
        let day_dir = self.root.join(format!("{}", ymd_i32(day)));
        let merged = day_dir.join(format!("{}.parquet", instrument));
        let mut ticks = if merged.exists() {
            read_ticks(&merged, instrument)?
        } else {
            Vec::new()
        };
        let parts = day_dir.join(instrument.to_string());
        ticks.extend(read_all_in_dir(&parts, instrument)?);
        ticks.sort_by_key(|t| t.dt);
        ticks.dedup_by_key(|t| (t.dt, t.instrument.clone()));
        Ok(ticks)
    }
}

/// 扫描某交易日目录：合并文件 `<instrument>.parquet` 与未合并小文件 `<instrument>/*.parquet`。
fn day_stats_in(dir: &Path, day: NaiveDate) -> Result<Vec<TickDayStat>> {
    let mut agg: BTreeMap<String, TickDayStat> = BTreeMap::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_file() {
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let stat = agg.entry(stem.to_string()).or_insert_with(|| TickDayStat {
                day,
                instrument: stem.to_string(),
                ..TickDayStat::default()
            });
            accumulate(stat, &path)?;
        } else if entry.file_type()?.is_dir() {
            let instrument = entry.file_name().to_string_lossy().to_string();
            let stat = agg
                .entry(instrument.clone())
                .or_insert_with(|| TickDayStat {
                    day,
                    instrument,
                    ..TickDayStat::default()
                });
            for file in std::fs::read_dir(&path)? {
                let file = file?;
                let file_path = file.path();
                if file_path.extension().and_then(|s| s.to_str()) != Some("parquet") {
                    continue;
                }
                accumulate(stat, &file_path)?;
            }
        }
    }
    Ok(agg.into_values().collect())
}

fn accumulate(stat: &mut TickDayStat, path: &Path) -> Result<()> {
    stat.files += 1;
    stat.bytes += std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let file = File::open(path)?;
    let builder = ParquetRecordBatchReaderBuilder::try_new(file)?;
    stat.ticks += builder.metadata().file_metadata().num_rows() as usize;
    Ok(())
}

fn read_all_in_dir(dir: &Path, instrument: &InstrumentId) -> Result<Vec<Tick>> {
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("parquet"))
        .collect();
    files.sort();
    let mut out = Vec::new();
    for f in files {
        out.extend(read_ticks(&f, instrument)?);
    }
    Ok(out)
}

fn tick_schema() -> Arc<Schema> {
    // 盘口五档：List<Struct<price, volume>>。旧文件没有该列，读取时按空处理。
    let level = DataType::Struct(Fields::from(vec![
        Field::new("price", DataType::Int64, false),
        Field::new("volume", DataType::Int64, false),
    ]));
    Arc::new(Schema::new(vec![
        Field::new("dt_ms", DataType::Int64, false),
        Field::new("trading_day", DataType::Int32, false),
        Field::new("last", DataType::Int64, false),
        Field::new("open", DataType::Int64, false),
        Field::new("high", DataType::Int64, false),
        Field::new("low", DataType::Int64, false),
        Field::new("pre_close", DataType::Int64, false),
        Field::new("volume", DataType::Int64, false),
        Field::new("open_interest", DataType::Int64, false),
        Field::new("bid1", DataType::Int64, true),
        Field::new("ask1", DataType::Int64, true),
        Field::new(
            "bids",
            DataType::List(Arc::new(Field::new("item", level.clone(), true))),
            true,
        ),
        Field::new(
            "asks",
            DataType::List(Arc::new(Field::new("item", level, true))),
            true,
        ),
    ]))
}

/// 把每个 tick 的盘口档位展平成 `List<Struct<price, volume>>` 列。
fn depth_list(values: &[&[yixin_core::DepthLevel]]) -> ArrayRef {
    let mut offsets: Vec<i32> = Vec::with_capacity(values.len() + 1);
    offsets.push(0);
    let mut prices: Vec<i64> = Vec::new();
    let mut volumes: Vec<i64> = Vec::new();
    for levels in values {
        for l in *levels {
            prices.push(l.price.ticks());
            volumes.push(l.volume);
        }
        offsets.push(prices.len() as i32);
    }
    let fields = Fields::from(vec![
        Field::new("price", DataType::Int64, false),
        Field::new("volume", DataType::Int64, false),
    ]);
    let inner = StructArray::new(
        fields.clone(),
        vec![
            Arc::new(Int64Array::from(prices)) as ArrayRef,
            Arc::new(Int64Array::from(volumes)) as ArrayRef,
        ],
        None,
    );
    let list = ListArray::new(
        Arc::new(Field::new("item", DataType::Struct(fields), true)),
        OffsetBuffer::new(ScalarBuffer::from(offsets)),
        Arc::new(inner),
        None,
    );
    Arc::new(list)
}

fn to_millis(dt: NaiveDateTime) -> i64 {
    DateTime::<Utc>::from_naive_utc_and_offset(dt, Utc).timestamp_millis()
}

fn write_ticks(path: &Path, ticks: &[Tick]) -> Result<()> {
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p)?;
    }
    let schema = tick_schema();
    let batch = RecordBatch::try_new(
        schema.clone(),
        vec![
            Arc::new(Int64Array::from(
                ticks.iter().map(|t| to_millis(t.dt)).collect::<Vec<_>>(),
            )),
            Arc::new(Int32Array::from(
                ticks
                    .iter()
                    .map(|t| ymd_i32(t.trading_day))
                    .collect::<Vec<_>>(),
            )),
            Arc::new(Int64Array::from(
                ticks.iter().map(|t| t.last.ticks()).collect::<Vec<_>>(),
            )),
            Arc::new(Int64Array::from(
                ticks.iter().map(|t| t.open.ticks()).collect::<Vec<_>>(),
            )),
            Arc::new(Int64Array::from(
                ticks.iter().map(|t| t.high.ticks()).collect::<Vec<_>>(),
            )),
            Arc::new(Int64Array::from(
                ticks.iter().map(|t| t.low.ticks()).collect::<Vec<_>>(),
            )),
            Arc::new(Int64Array::from(
                ticks
                    .iter()
                    .map(|t| t.pre_close.ticks())
                    .collect::<Vec<_>>(),
            )),
            Arc::new(Int64Array::from(
                ticks.iter().map(|t| t.volume).collect::<Vec<_>>(),
            )),
            Arc::new(Int64Array::from(
                ticks.iter().map(|t| t.open_interest).collect::<Vec<_>>(),
            )),
            Arc::new(Int64Array::from(
                ticks
                    .iter()
                    .map(|t| t.bid1.map(|p| p.ticks()))
                    .collect::<Vec<_>>(),
            )),
            Arc::new(Int64Array::from(
                ticks
                    .iter()
                    .map(|t| t.ask1.map(|p| p.ticks()))
                    .collect::<Vec<_>>(),
            )),
            depth_list(&ticks.iter().map(|t| t.bids.as_slice()).collect::<Vec<_>>()),
            depth_list(&ticks.iter().map(|t| t.asks.as_slice()).collect::<Vec<_>>()),
        ],
    )?;
    let props = WriterProperties::builder()
        .set_compression(Compression::SNAPPY)
        .build();
    // 先写临时文件再原子替换：读取方（tick 查询/回放）不会读到写了一半的 Parquet。
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    let written = (|| -> Result<()> {
        let file = File::create(&tmp)?;
        let mut writer = ArrowWriter::try_new(file, schema, Some(props))?;
        writer.write(&batch)?;
        writer.close()?;
        Ok(())
    })();
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn read_ticks(path: &Path, instrument: &InstrumentId) -> Result<Vec<Tick>> {
    let file = File::open(path)?;
    let reader = ParquetRecordBatchReaderBuilder::try_new(file)?.build()?;
    let mut out = Vec::new();
    for batch in reader {
        let batch = batch?;
        let idx = |name: &str| -> Result<usize> {
            batch
                .schema()
                .index_of(name)
                .map_err(|_| DataError::Schema(format!("缺少列 {name}")))
        };
        let i64c = |name: &str| -> Result<&Int64Array> {
            batch
                .column(idx(name)?)
                .as_any()
                .downcast_ref::<Int64Array>()
                .ok_or_else(|| DataError::Schema(format!("列 {name} 不是 Int64")))
        };
        let dt = i64c("dt_ms")?;
        let td = batch
            .column(idx("trading_day")?)
            .as_any()
            .downcast_ref::<Int32Array>()
            .ok_or_else(|| DataError::Schema("trading_day 不是 Int32".into()))?;
        let last = i64c("last")?;
        let open = i64c("open")?;
        let high = i64c("high")?;
        let low = i64c("low")?;
        let pre_close = i64c("pre_close")?;
        let volume = i64c("volume")?;
        let oi = i64c("open_interest")?;
        let bid1 = i64c("bid1")?;
        let ask1 = i64c("ask1")?;
        // 旧文件可能没有盘口列：缺失时按空档处理，不报错。
        let depth = |name: &str| -> Option<&ListArray> {
            let i = batch.schema().index_of(name).ok()?;
            batch.column(i).as_any().downcast_ref::<ListArray>()
        };
        let bids = depth("bids");
        let asks = depth("asks");
        for i in 0..batch.num_rows() {
            let dt = DateTime::<Utc>::from_timestamp_millis(dt.value(i))
                .map(|d| d.naive_utc())
                .ok_or_else(|| DataError::Schema("非法 tick 时间戳".into()))?;
            let trading_day =
                from_ymd_i32(td.value(i)).ok_or_else(|| DataError::Schema("非法交易日".into()))?;
            out.push(Tick {
                instrument: instrument.clone(),
                trading_day,
                dt,
                last: Price(last.value(i)),
                open: Price(open.value(i)),
                high: Price(high.value(i)),
                low: Price(low.value(i)),
                pre_close: Price(pre_close.value(i)),
                volume: volume.value(i),
                open_interest: oi.value(i),
                bid1: (!bid1.is_null(i)).then(|| Price(bid1.value(i))),
                ask1: (!ask1.is_null(i)).then(|| Price(ask1.value(i))),
                limit_up: None,
                limit_down: None,
                bids: read_levels(bids, i),
                asks: read_levels(asks, i),
            });
        }
    }
    Ok(out)
}

/// 从 List<Struct<price, volume>> 列取第 `row` 行的盘口档位。
fn read_levels(col: Option<&ListArray>, row: usize) -> Vec<yixin_core::DepthLevel> {
    let Some(col) = col else {
        return Vec::new();
    };
    if col.is_null(row) {
        return Vec::new();
    }
    let value = col.value(row);
    let Some(st) = value.as_any().downcast_ref::<StructArray>() else {
        return Vec::new();
    };
    let prices = st.column(0).as_any().downcast_ref::<Int64Array>();
    let volumes = st.column(1).as_any().downcast_ref::<Int64Array>();
    let (Some(prices), Some(volumes)) = (prices, volumes) else {
        return Vec::new();
    };
    (0..st.len())
        .map(|k| yixin_core::DepthLevel {
            price: Price(prices.value(k)),
            volume: volumes.value(k),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tick(day: u32, sec: u32, px: i64) -> Tick {
        let d = NaiveDate::from_ymd_opt(2026, 11, day).unwrap();
        Tick {
            instrument: "SHFE.rb2601".parse().unwrap(),
            trading_day: d,
            dt: d.and_hms_opt(9, 0, sec).unwrap(),
            last: Price(px),
            open: Price(3000),
            high: Price(3100),
            low: Price(2900),
            pre_close: Price(2990),
            volume: 100 + sec as i64,
            open_interest: 50_000,
            bid1: Some(Price(px)),
            ask1: Some(Price(px + 1)),
            limit_up: None,
            limit_down: None,
            bids: Vec::new(),
            asks: Vec::new(),
        }
    }

    #[test]
    fn depth_roundtrip() {
        let tmp = tempfile::tempdir().unwrap();
        let mut rec = TickRecorder::new(tmp.path());
        let mut t = tick(13, 1, 3000);
        t.bids = vec![
            yixin_core::DepthLevel {
                price: Price(2999),
                volume: 5,
            },
            yixin_core::DepthLevel {
                price: Price(2998),
                volume: 7,
            },
        ];
        t.asks = vec![yixin_core::DepthLevel {
            price: Price(3001),
            volume: 3,
        }];
        rec.push(t);
        rec.flush().unwrap();

        let inst: InstrumentId = "SHFE.rb2601".parse().unwrap();
        let day = NaiveDate::from_ymd_opt(2026, 11, 13).unwrap();
        let got = rec.read_day(day, &inst).unwrap();
        assert_eq!(got[0].bids.len(), 2, "五档买盘应完整回读");
        assert_eq!(got[0].bids[0].price, Price(2999));
        assert_eq!(got[0].bids[1].volume, 7);
        assert_eq!(got[0].asks[0].price, Price(3001));
        assert_eq!(got[0].asks[0].volume, 3);
    }

    #[test]
    fn flush_and_compact_roundtrip() {
        let tmp = tempfile::tempdir().unwrap();
        let mut rec = TickRecorder::new(tmp.path());
        for s in 0..5 {
            rec.push(tick(13, s, 3000 + s as i64));
        }
        assert_eq!(rec.flush().unwrap(), 5);
        assert_eq!(rec.buffered(), 0);

        let day = NaiveDate::from_ymd_opt(2026, 11, 13).unwrap();
        let inst: InstrumentId = "SHFE.rb2601".parse().unwrap();
        let raw = rec.read_day(day, &inst).unwrap();
        assert_eq!(raw.len(), 5);

        assert_eq!(rec.compact(day).unwrap(), 5);
        let compacted = rec.read_day(day, &inst).unwrap();
        assert_eq!(compacted.len(), 5);
        assert_eq!(compacted.last().unwrap().last, Price(3004));
        assert!(compacted.last().unwrap().bid1.is_some());
    }

    #[test]
    fn empty_flush_is_noop() {
        let tmp = tempfile::tempdir().unwrap();
        let mut rec = TickRecorder::new(tmp.path());
        assert_eq!(rec.flush().unwrap(), 0);
    }

    /// 跨进程写锁的进程内兜底：同一 (交易日, 合约) 的第二把句柄必须拿不到排他锁。
    #[test]
    fn write_lock_is_exclusive_across_handles() {
        let tmp = tempfile::tempdir().unwrap();
        let inst: InstrumentId = "SHFE.rb2601".parse().unwrap();
        let day = NaiveDate::from_ymd_opt(2026, 11, 13).unwrap();
        let guard = WriteGuard::acquire(tmp.path(), day, &inst).unwrap();
        let second = File::options()
            .read(true)
            .write(true)
            .create(true)
            .open(lock_path(tmp.path(), day, &inst))
            .unwrap();
        assert!(
            second.try_lock_exclusive().is_err(),
            "第二把句柄不应获得排他锁"
        );
        drop(guard);
        assert!(second.lock_exclusive().is_ok(), "锁随句柄释放后应可再获取");
    }

    #[test]
    fn stats_aggregate_merged_and_partial_files() {
        let tmp = tempfile::tempdir().unwrap();
        let mut rec = TickRecorder::new(tmp.path());
        for s in 0..3 {
            rec.push(tick(13, s, 3000 + s as i64));
        }
        rec.flush().unwrap();
        let day = NaiveDate::from_ymd_opt(2026, 11, 13).unwrap();
        let before = rec.stats().unwrap();
        assert_eq!(before.len(), 1);
        assert_eq!(before[0].ticks, 3);
        assert!(before[0].bytes > 0);

        // compact 后仍是同一合约同一交易日，只多一条合并文件统计口径。
        rec.compact(day).unwrap();
        let after = rec.stats().unwrap();
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].ticks, 3);
        assert_eq!(after[0].instrument, "SHFE.rb2601");
        assert_eq!(rec.day_stats(day).unwrap().len(), 1);
    }
}
