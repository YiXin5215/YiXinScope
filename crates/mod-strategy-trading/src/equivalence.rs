//! 脚本 → 原生转换护栏：记录每次等价性对比的通过结果（M4-3）。
//!
//! 规则：原生实现必须在 `yixin-scope compare` 中与参考脚本成交对齐后才允许进入
//! 实盘策略清单。对比通过时把「原生标识 / 参考脚本 / 通过时间 / 对齐笔数」
//! 写进 `config/equivalence.json`；添加或恢复原生策略实例时以此为准。
//!
//! 脚本保留为参考实现不删除，记录只增不改（同一原生策略以最近一次为准）。

use std::path::Path;

use serde::{Deserialize, Serialize};

use yixin_scope_app::error::{AppError, AppResult};
use yixin_scope_app::paths::AppPaths;

/// 记录文件名（位于 `config/` 下）。
pub const EQUIVALENCE_FILE: &str = "equivalence.json";

/// 一次等价性对比的通过记录。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EquivalenceRecord {
    /// 原生策略标识（`sma_cross` / `breakout`）。
    pub native: String,
    /// 参考脚本名（`strategies/<script>.rhai`）。
    pub script: String,
    /// 通过时间（RFC3339，本地时区）。
    pub passed_at: String,
    /// 对比覆盖的 K 线根数。
    pub bars: usize,
    /// 价格容差（tick）。
    pub price_ticks: f64,
    /// 成功对齐的成交笔数。
    pub matched: usize,
}

/// 原生策略标识：脚本策略返回 `None`（脚本不受此护栏约束）。
pub fn native_kind(strategy: &yixin_scope_app::dto::StrategyRef) -> Option<&'static str> {
    match strategy {
        yixin_scope_app::dto::StrategyRef::SmaCross { .. } => Some("sma_cross"),
        yixin_scope_app::dto::StrategyRef::Breakout { .. } => Some("breakout"),
        yixin_scope_app::dto::StrategyRef::Spread { .. } => Some("spread"),
        yixin_scope_app::dto::StrategyRef::SpreadOls { .. } => Some("spread_ols"),
        yixin_scope_app::dto::StrategyRef::SpreadFixed { .. } => Some("spread_fixed"),
        yixin_scope_app::dto::StrategyRef::Script { .. } => None,
    }
}

/// 读取全部记录；文件缺失或损坏时返回空表（护栏按「未通过」处理）。
pub fn load_records(paths: &AppPaths) -> Vec<EquivalenceRecord> {
    let file = paths.config_file(EQUIVALENCE_FILE);
    std::fs::read_to_string(file)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// 某个原生策略是否已有通过记录。
pub fn has_passed(paths: &AppPaths, native: &str) -> bool {
    load_records(paths).iter().any(|r| r.native == native)
}

/// 写入一条通过记录（同一原生策略以最近一次为准）。
pub fn record(paths: &AppPaths, record: EquivalenceRecord) -> AppResult<()> {
    let file = paths.config_file(EQUIVALENCE_FILE);
    let mut records = load_records(paths);
    records.retain(|r| r.native != record.native);
    records.push(record);
    records.sort_by(|a, b| a.native.cmp(&b.native));
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let json = serde_json::to_string_pretty(&records)?;
    std::fs::write(&file, json).map_err(|e| {
        AppError::Io(std::io::Error::new(
            e.kind(),
            format!("写入等价性记录失败: {e}"),
        ))
    })
}

/// 护栏校验：原生策略未通过等价性对比时给出可执行的错误提示。
pub fn ensure_allowed(
    paths: &AppPaths,
    strategy: &yixin_scope_app::dto::StrategyRef,
) -> AppResult<()> {
    let Some(native) = native_kind(strategy) else {
        return Ok(());
    };
    if has_passed(paths, native) {
        return Ok(());
    }
    Err(AppError::Invalid(format!(
        "原生策略 {native} 尚未通过等价性对比，禁止进入实盘：先运行 \
         `yixin-scope compare --script <参考脚本> --native {native}`，通过后会自动写入 {}",
        Path::new(EQUIVALENCE_FILE).display()
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use yixin_scope_app::dto::StrategyRef;

    fn record_for(native: &str) -> EquivalenceRecord {
        EquivalenceRecord {
            native: native.to_string(),
            script: "pair_arb".to_string(),
            passed_at: "2026-11-13T09:00:00+08:00".to_string(),
            bars: 500,
            price_ticks: 1.0,
            matched: 42,
        }
    }

    #[test]
    fn record_upserts_and_guards_native_strategies() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = AppPaths::new(tmp.path());
        let native = StrategyRef::SmaCross {
            fast: 5,
            slow: 20,
            lots: 1,
        };
        // 未对比过的原生策略不允许进入实盘，脚本策略不受限。
        assert!(ensure_allowed(&paths, &native).is_err());
        assert!(ensure_allowed(&paths, &StrategyRef::Script { name: "s".into() }).is_ok());

        record(&paths, record_for("sma_cross")).unwrap();
        // 重复记录以最近一次为准，不产生重复条目。
        let mut newer = record_for("sma_cross");
        newer.matched = 50;
        record(&paths, newer).unwrap();
        let records = load_records(&paths);
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].matched, 50);
        assert!(ensure_allowed(&paths, &native).is_ok());

        // 另一个原生策略仍是未通过状态。
        assert!(
            ensure_allowed(
                &paths,
                &StrategyRef::Breakout {
                    entry: 20,
                    exit: 10,
                    lots: 1
                }
            )
            .is_err()
        );
    }
}
