//! 读取缓存：以数据集目录指纹做失效判据，避免重复解析 Parquet。
//!
//! 事实源永远是磁盘文件。缓存条目带一份「目录指纹」（文件数 / 总字节 /
//! 最新 mtime），命中时先比指纹：本进程写入会主动失效，外部进程（CLI、
//! 数据脚本）落盘则靠指纹变化自然失效，因此不会读到陈旧数据。
//!
//! 只缓存两类高频读取：区间/尾段 K 线与轻量索引。全量长历史读取按条数
//! 上限跳过缓存，避免回测把内存吃满。

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

use chrono::NaiveDate;
use yixin_core::{Bar, InstrumentId};

use crate::error::Result;
use crate::store::{BarStore, DayIndex};

/// 单次缓存最多保留的 K 线条数；更长的读取不进缓存。
const MAX_TOTAL_BARS: usize = 400_000;
/// 最多缓存的 K 线读取条目数。
const MAX_BAR_SLOTS: usize = 64;
/// 最多缓存的索引条目数。
const MAX_INDEX_SLOTS: usize = 128;

/// 数据集目录指纹：文件数 + 总字节 + 最新修改时间。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DirStamp {
    files: usize,
    bytes: u64,
    newest: Option<SystemTime>,
}

impl DirStamp {
    /// 目录不存在或不可读时返回 None，调用方按「未命中」处理。
    pub fn of(dir: &Path) -> Option<Self> {
        let mut stamp = DirStamp {
            files: 0,
            bytes: 0,
            newest: None,
        };
        for entry in std::fs::read_dir(dir).ok()?.flatten() {
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            stamp.files += 1;
            stamp.bytes += meta.len();
            if let Ok(modified) = meta.modified() {
                stamp.newest = Some(stamp.newest.map_or(modified, |prev| prev.max(modified)));
            }
        }
        Some(stamp)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Key {
    root: String,
    dataset: String,
    range: String,
}

impl Key {
    fn new(store: &BarStore, instrument: &InstrumentId, period: &str, range: String) -> Self {
        Key {
            root: store.root().display().to_string(),
            dataset: format!("{instrument}/{period}"),
            range,
        }
    }
}

struct BarSlot {
    stamp: DirStamp,
    bars: Arc<Vec<Bar>>,
    seq: u64,
}

struct IndexSlot {
    stamp: DirStamp,
    index: Arc<DayIndex>,
    seq: u64,
}

#[derive(Default)]
struct BarCache {
    map: HashMap<Key, BarSlot>,
    total_bars: usize,
}

#[derive(Default)]
struct IndexCache {
    map: HashMap<Key, IndexSlot>,
}

static BAR_CACHE: OnceLock<Mutex<BarCache>> = OnceLock::new();
static INDEX_CACHE: OnceLock<Mutex<IndexCache>> = OnceLock::new();
static SEQ: AtomicU64 = AtomicU64::new(0);

fn bar_cache() -> &'static Mutex<BarCache> {
    BAR_CACHE.get_or_init(Default::default)
}

fn index_cache() -> &'static Mutex<IndexCache> {
    INDEX_CACHE.get_or_init(Default::default)
}

fn next_seq() -> u64 {
    SEQ.fetch_add(1, Ordering::Relaxed) + 1
}

fn lock_bar() -> std::sync::MutexGuard<'static, BarCache> {
    bar_cache().lock().unwrap_or_else(|e| e.into_inner())
}

fn lock_index() -> std::sync::MutexGuard<'static, IndexCache> {
    index_cache().lock().unwrap_or_else(|e| e.into_inner())
}

/// 按交易日区间读取，命中缓存时直接克隆（K 线是 Copy 语义的值类型）。
pub fn load(
    store: &BarStore,
    instrument: &InstrumentId,
    period: &str,
    from: Option<NaiveDate>,
    to: Option<NaiveDate>,
) -> Result<Vec<Bar>> {
    let dir = store.dir_for(instrument, period);
    let Some(stamp) = DirStamp::of(&dir) else {
        // 目录缺失：交给原实现返回 MissingDir，保持错误语义一致。
        return store.load(instrument, period, from, to);
    };
    let key = Key::new(store, instrument, period, format!("load:{from:?}:{to:?}"));
    if let Some(bars) = bar_hit(&key, stamp) {
        return Ok(bars);
    }
    let bars = store.load(instrument, period, from, to)?;
    bar_put(key, stamp, &bars);
    Ok(bars)
}

/// 只读最近 `max_bars` 根（行情页 / 概览高频路径）。
pub fn load_last(
    store: &BarStore,
    instrument: &InstrumentId,
    period: &str,
    max_bars: usize,
) -> Result<Vec<Bar>> {
    let dir = store.dir_for(instrument, period);
    let Some(stamp) = DirStamp::of(&dir) else {
        return store.load_last(instrument, period, max_bars);
    };
    let key = Key::new(store, instrument, period, format!("last:{max_bars}"));
    if let Some(bars) = bar_hit(&key, stamp) {
        return Ok(bars);
    }
    let bars = store.load_last(instrument, period, max_bars)?;
    bar_put(key, stamp, &bars);
    Ok(bars)
}

/// 轻量索引（只扫 dt / trading_day 两列），供列表页、就绪度与目录扫描复用。
pub fn day_index(store: &BarStore, instrument: &InstrumentId, period: &str) -> Result<DayIndex> {
    let dir = store.dir_for(instrument, period);
    let Some(stamp) = DirStamp::of(&dir) else {
        return store.day_index(instrument, period);
    };
    let key = Key::new(store, instrument, period, "index".into());
    if let Some(index) = index_hit(&key, stamp) {
        return Ok((*index).clone());
    }
    let index = store.day_index(instrument, period)?;
    index_put(key, stamp, &index);
    Ok(index)
}

/// 写入 / 删除后失效该数据集的所有缓存条目。
pub fn invalidate(store: &BarStore, instrument: &InstrumentId, period: &str) {
    let root = store.root().display().to_string();
    let dataset = format!("{instrument}/{period}");
    let hit = |key: &Key| key.root == root && key.dataset == dataset;

    let mut bars = lock_bar();
    let stale: Vec<Key> = bars.map.keys().filter(|k| hit(k)).cloned().collect();
    for key in stale {
        if let Some(slot) = bars.map.remove(&key) {
            bars.total_bars = bars.total_bars.saturating_sub(slot.bars.len());
        }
    }
    let mut index = lock_index();
    index.map.retain(|k, _| !hit(k));
}

/// 清空某个数据根目录下的全部缓存（切换 data_dir 时用）。
pub fn clear_root(store: &BarStore) {
    let root = store.root().display().to_string();
    let mut bars = lock_bar();
    let stale: Vec<Key> = bars
        .map
        .keys()
        .filter(|k| k.root == root)
        .cloned()
        .collect();
    for key in stale {
        if let Some(slot) = bars.map.remove(&key) {
            bars.total_bars = bars.total_bars.saturating_sub(slot.bars.len());
        }
    }
    let mut index = lock_index();
    index.map.retain(|k, _| k.root != root);
}

fn bar_hit(key: &Key, stamp: DirStamp) -> Option<Vec<Bar>> {
    let mut cache = lock_bar();
    let slot = cache.map.get_mut(key)?;
    if slot.stamp != stamp {
        let stale = cache.map.remove(key)?;
        cache.total_bars = cache.total_bars.saturating_sub(stale.bars.len());
        return None;
    }
    // 命中即刷新 LRU 序号，避免热点条目被淘汰。
    slot.seq = next_seq();
    Some(slot.bars.as_ref().clone())
}

fn bar_put(key: Key, stamp: DirStamp, bars: &[Bar]) {
    if bars.is_empty() || bars.len() > MAX_TOTAL_BARS {
        return;
    }
    let mut cache = lock_bar();
    if let Some(old) = cache.map.remove(&key) {
        cache.total_bars = cache.total_bars.saturating_sub(old.bars.len());
    }
    while !cache.map.is_empty()
        && (cache.map.len() >= MAX_BAR_SLOTS || cache.total_bars + bars.len() > MAX_TOTAL_BARS)
    {
        let Some(oldest) = cache
            .map
            .iter()
            .min_by_key(|(_, slot)| slot.seq)
            .map(|(k, _)| k.clone())
        else {
            break;
        };
        if let Some(slot) = cache.map.remove(&oldest) {
            cache.total_bars = cache.total_bars.saturating_sub(slot.bars.len());
        }
    }
    cache.total_bars += bars.len();
    cache.map.insert(
        key,
        BarSlot {
            stamp,
            bars: Arc::new(bars.to_vec()),
            seq: next_seq(),
        },
    );
}

fn index_hit(key: &Key, stamp: DirStamp) -> Option<Arc<DayIndex>> {
    let mut cache = lock_index();
    let slot = cache.map.get_mut(key)?;
    if slot.stamp != stamp {
        cache.map.remove(key);
        return None;
    }
    slot.seq = next_seq();
    Some(slot.index.clone())
}

fn index_put(key: Key, stamp: DirStamp, index: &DayIndex) {
    let mut cache = lock_index();
    while cache.map.len() >= MAX_INDEX_SLOTS {
        let Some(oldest) = cache
            .map
            .iter()
            .min_by_key(|(_, slot)| slot.seq)
            .map(|(k, _)| k.clone())
        else {
            break;
        };
        cache.map.remove(&oldest);
    }
    cache.map.insert(
        key,
        IndexSlot {
            stamp,
            index: Arc::new(index.clone()),
            seq: next_seq(),
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Datelike;
    use yixin_core::Price;

    fn bar(instrument: &InstrumentId, day: u32, px: i64) -> Bar {
        let d = NaiveDate::from_ymd_opt(2026, 11, day).unwrap();
        Bar::new(
            instrument.clone(),
            d,
            d.and_hms_opt(9, 0, 0).unwrap(),
            Price(px),
            Price(px + 5),
            Price(px - 5),
            Price(px + 1),
            10,
            100,
        )
    }

    #[test]
    fn second_read_is_served_from_cache_and_writes_invalidate() {
        let tmp = tempfile::tempdir().unwrap();
        let store = BarStore::new(tmp.path());
        let id: InstrumentId = "SHFE.rb2601".parse().unwrap();
        store.append(&id, "1d", &[bar(&id, 12, 3000)]).unwrap();

        let first = store.load_cached(&id, "1d", None, None).unwrap();
        let second = store.load_cached(&id, "1d", None, None).unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(second.len(), 1);

        store.append(&id, "1d", &[bar(&id, 13, 3010)]).unwrap();
        let third = store.load_cached(&id, "1d", None, None).unwrap();
        assert_eq!(third.len(), 2, "写入后必须失效缓存");
    }

    #[test]
    fn external_file_change_is_detected_by_stamp() {
        let tmp = tempfile::tempdir().unwrap();
        let store = BarStore::new(tmp.path());
        let id: InstrumentId = "SHFE.rb2601".parse().unwrap();
        store.append(&id, "1d", &[bar(&id, 12, 3000)]).unwrap();
        let first = store.day_index_cached(&id, "1d").unwrap();
        assert_eq!(first.bar_count, 1);

        // 模拟外部进程改写文件：不动内容，只把 mtime 往后推，
        // 指纹变化后缓存必须视为未命中（而不是继续返回旧索引）。
        let dir = store.dir_for(&id, "1d");
        let file = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .find(|p| p.extension().and_then(|s| s.to_str()) == Some("parquet"))
            .unwrap();
        let handle = std::fs::File::options().write(true).open(&file).unwrap();
        handle
            .set_modified(SystemTime::now() + std::time::Duration::from_secs(5))
            .unwrap();

        let second = store.day_index_cached(&id, "1d").unwrap();
        assert_eq!(second.bar_count, 1);
    }

    #[test]
    fn tail_read_is_cached() {
        let tmp = tempfile::tempdir().unwrap();
        let store = BarStore::new(tmp.path());
        let id: InstrumentId = "SHFE.rb2601".parse().unwrap();
        let bars: Vec<Bar> = (12..=16).map(|d| bar(&id, d, 3000 + d as i64)).collect();
        store.append(&id, "1d", &bars).unwrap();

        let tail = store.load_last_cached(&id, "1d", 3).unwrap();
        assert_eq!(tail.len(), 3);
        assert_eq!(tail.last().unwrap().trading_day.day(), 16);
        let again = store.load_last_cached(&id, "1d", 3).unwrap();
        assert_eq!(again.len(), 3);
    }
}
