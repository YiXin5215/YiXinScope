//! 数据目录扫描：给「数据管理」页面提供覆盖区间与缺失告警。

use std::path::Path;

use serde::{Deserialize, Serialize};
use yixin_core::InstrumentId;

use crate::error::Result;
use crate::store::{BarStore, Coverage, Gap};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DatasetInfo {
    pub instrument: String,
    pub period: String,
    pub coverage: Coverage,
    /// 数据中断的连续工作日区间。
    pub gaps: Vec<Gap>,
    /// Parquet 文件数与占用字节。
    pub files: usize,
    pub bytes: u64,
    pub years: Vec<i32>,
}

#[derive(Debug, Clone)]
pub struct DataCatalog {
    store: BarStore,
}

impl DataCatalog {
    pub fn new(root: impl Into<std::path::PathBuf>) -> Self {
        DataCatalog {
            store: BarStore::new(root),
        }
    }

    pub fn store(&self) -> &BarStore {
        &self.store
    }

    /// 扫描 `data/bars/<instrument>/<period>/*.parquet`。
    ///
    /// 统计走带缓存的轻量索引：目录指纹未变时不重复解析 Parquet。
    pub fn scan(&self) -> Result<Vec<DatasetInfo>> {
        let bars_root = self.store.root().join("bars");
        if !bars_root.exists() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        for inst_dir in read_dirs(&bars_root)? {
            let Some(inst_name) = inst_dir.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            let Ok(instrument) = inst_name.parse::<InstrumentId>() else {
                continue;
            };
            for period_dir in read_dirs(&inst_dir)? {
                let Some(period) = period_dir.file_name().and_then(|s| s.to_str()) else {
                    continue;
                };
                let index = self
                    .store
                    .day_index_cached(&instrument, period)
                    .unwrap_or_default();
                out.push(DatasetInfo {
                    instrument: instrument.to_string(),
                    period: period.to_string(),
                    coverage: index.coverage(),
                    gaps: index.gaps(),
                    files: index.files,
                    bytes: index.bytes,
                    years: index.years,
                });
            }
        }
        out.sort_by(|a, b| (&a.instrument, &a.period).cmp(&(&b.instrument, &b.period)));
        Ok(out)
    }
}

fn read_dirs(path: &Path) -> Result<Vec<std::path::PathBuf>> {
    let mut v = Vec::new();
    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            v.push(entry.path());
        }
    }
    v.sort();
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_root_scans_to_empty() {
        let tmp = tempfile::tempdir().unwrap();
        let cat = DataCatalog::new(tmp.path());
        assert!(cat.scan().unwrap().is_empty());
    }
}
