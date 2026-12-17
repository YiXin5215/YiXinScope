//! 持仓快照落盘：会话运行期间按变化保存，供非会话期间查看最近与历史持仓。

use std::path::{Path, PathBuf};

use chrono::{NaiveDate, NaiveDateTime};
use serde::{Deserialize, Serialize};
use yixin_core::{Account, Position};

use yixin_scope_app::error::{AppError, AppResult};

/// 一次落盘的持仓快照。
#[derive(Debug, Clone, Serialize, Deserialize, ts_rs::TS)]
pub struct StoredPositionSnapshot {
    pub ts: NaiveDateTime,
    pub account_name: String,
    /// "paper" | "ctp"
    #[ts(type = "\"paper\" | \"ctp\"")]
    pub mode: String,
    pub trading_day: Option<NaiveDate>,
    pub account: Account,
    pub positions: Vec<Position>,
}

/// 按账户保存持仓快照：`<root>/<账户>/latest.json` 与 `daily/<YYYYMMDD>.json`。
#[derive(Debug, Clone)]
pub struct PositionStore {
    root: PathBuf,
}

impl PositionStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        PositionStore { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// 账户名去掉路径分隔符，避免拼出非法目录。
    fn account_key(account: &str) -> String {
        let key: String = account
            .chars()
            .map(|c| {
                if matches!(c, '/' | '\\' | ':') {
                    '_'
                } else {
                    c
                }
            })
            .collect();
        if key.trim().is_empty() {
            "default".into()
        } else {
            key
        }
    }

    fn account_dir(&self, account: &str) -> PathBuf {
        self.root.join(Self::account_key(account))
    }

    /// 写入最近快照与当日快照（同日覆盖），返回 `latest.json` 路径。
    pub fn save(&self, snap: &StoredPositionSnapshot) -> AppResult<PathBuf> {
        let dir = self.account_dir(&snap.account_name);
        let daily_dir = dir.join("daily");
        std::fs::create_dir_all(&daily_dir)?;
        let day = snap.trading_day.unwrap_or_else(|| snap.ts.date());
        let text = serde_json::to_string_pretty(snap)?;
        let daily = daily_dir.join(format!("{}.json", day.format("%Y%m%d")));
        write_atomic(&daily, &text)?;
        let latest = dir.join("latest.json");
        write_atomic(&latest, &text)?;
        Ok(latest)
    }

    pub fn latest(&self, account: &str) -> AppResult<Option<StoredPositionSnapshot>> {
        let path = self.account_dir(account).join("latest.json");
        if !path.exists() {
            return Ok(None);
        }
        let text = std::fs::read_to_string(path)?;
        Ok(Some(serde_json::from_str(&text)?))
    }

    /// 按时间倒序读取日快照，最多 `limit` 条。
    pub fn history(&self, account: &str, limit: usize) -> AppResult<Vec<StoredPositionSnapshot>> {
        let dir = self.account_dir(account).join("daily");
        if !dir.is_dir() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        for entry in std::fs::read_dir(dir)? {
            let path = entry?.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let parsed = std::fs::read_to_string(&path)
                .map_err(AppError::from)
                .and_then(|text| {
                    serde_json::from_str::<StoredPositionSnapshot>(&text).map_err(AppError::from)
                });
            match parsed {
                Ok(snap) => out.push(snap),
                Err(e) => tracing::warn!(path = %path.display(), error = %e, "持仓快照解析失败"),
            }
        }
        out.sort_by(|a, b| b.ts.cmp(&a.ts));
        out.truncate(limit.max(1));
        Ok(out)
    }
}

/// 原子写：先写同目录临时文件再 rename，进程被杀也不会留下半截 JSON。
fn write_atomic(path: &Path, text: &str) -> AppResult<()> {
    let mut tmp = path.as_os_str().to_os_string();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use yixin_core::Side;

    fn snapshot(account: &str, day: NaiveDate, qty: i64) -> StoredPositionSnapshot {
        let mut position = Position::new("SHFE.rb2601".parse().unwrap(), Side::Long);
        position.today_qty = qty;
        StoredPositionSnapshot {
            ts: day.and_hms_opt(15, 0, 0).unwrap(),
            account_name: account.into(),
            mode: "paper".into(),
            trading_day: Some(day),
            account: Account::new(yixin_core::Money::from_yuan(100_000.0)),
            positions: vec![position],
        }
    }

    fn temp_dir(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("rt_positions_{}_{}", tag, std::process::id()))
    }

    #[test]
    fn save_latest_and_history_roundtrip() {
        let dir = temp_dir("roundtrip");
        let _ = std::fs::remove_dir_all(&dir);
        let store = PositionStore::new(&dir);
        assert!(store.latest("模拟盘").unwrap().is_none());

        let d1 = NaiveDate::from_ymd_opt(2026, 11, 17).unwrap();
        let d2 = NaiveDate::from_ymd_opt(2026, 11, 18).unwrap();
        store.save(&snapshot("模拟盘", d1, 2)).unwrap();
        store.save(&snapshot("模拟盘", d2, 3)).unwrap();
        assert_eq!(
            store.latest("模拟盘").unwrap().unwrap().positions[0].today_qty,
            3
        );

        let history = store.history("模拟盘", 30).unwrap();
        assert_eq!(history.len(), 2);
        assert_eq!(history[0].trading_day, Some(d2));

        // 同一交易日覆盖写，不产生重复记录。
        store.save(&snapshot("模拟盘", d2, 5)).unwrap();
        let history = store.history("模拟盘", 30).unwrap();
        assert_eq!(history.len(), 2);
        assert_eq!(history[0].positions[0].today_qty, 5);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn account_name_is_sanitized() {
        let dir = temp_dir("sanitize");
        let _ = std::fs::remove_dir_all(&dir);
        let store = PositionStore::new(&dir);
        let day = NaiveDate::from_ymd_opt(2026, 11, 18).unwrap();
        store.save(&snapshot("a/b:c", day, 1)).unwrap();
        assert!(dir.join("a_b_c").join("latest.json").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
