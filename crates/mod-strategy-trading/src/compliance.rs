//! 合规日志：把「监测 + 拦截」事件独立落盘成 JSONL。
//!
//! 与 `logs/yixin-scope.log.*` 的分工：
//! - 运行日志（tracing）给**人**看：排障、追上下文；
//! - 合规日志给**监管/柜台**看：字段固定、一行一事件，可直接 grep、导 CSV
//!   或整包作为「拦截日志」附件；报告里"提供拦截日志和代码走查"即指向它。
//!
//! 目录：`<root>/logs/compliance/<账户或 paper>/<YYYYMMDD>.jsonl`，
//! 与 `logs/` 同级，便于整包取证。

use std::path::{Path, PathBuf};

use chrono::{NaiveDate, NaiveDateTime};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::journal::{append_jsonl, jsonl_day_path, jsonl_days, read_jsonl};
use crate::order_journal::JournalArchive;
use yixin_scope_app::error::AppResult;

/// 合规事件类型。`risk_*` 为本地风控，`order_*` 为柜台回报。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ComplianceKind {
    /// 风控告警（账户级监控 + 报撤单笔数预警）。
    RiskWarn,
    /// 报单被本地风控拒绝（含熔断、资金不足、超笔数等）。
    RiskReject,
    /// 撤单被本地风控/频控拒绝。
    CancelRejected,
    /// 熔断生效（暂停开仓）。
    HaltEngaged,
    /// 熔断解除（恢复开仓）。
    HaltReleased,
    /// 柜台/交易所返回的委托拒绝（含错误码）。
    OrderRejected,
    /// 柜台连接状态变化（断开、重连成功等）。
    ConnEvent,
    /// 批量撤单汇总。
    BatchCancel,
    /// 重复报单/重复撤单命中。
    DuplicateOrder,
    /// 风控阈值/配置变更（留痕，F-TH-01）。
    ConfigChange,
    /// 报撤单笔数统计快照（周期性留痕，F-LG-03）。
    StatsSnapshot,
}

impl ComplianceKind {
    /// 语义标签，写日志与导 CSV 时作为列值。
    pub fn as_str(self) -> &'static str {
        match self {
            ComplianceKind::RiskWarn => "risk_warn",
            ComplianceKind::RiskReject => "risk_reject",
            ComplianceKind::CancelRejected => "cancel_rejected",
            ComplianceKind::HaltEngaged => "halt_engaged",
            ComplianceKind::HaltReleased => "halt_released",
            ComplianceKind::OrderRejected => "order_rejected",
            ComplianceKind::ConnEvent => "conn_event",
            ComplianceKind::BatchCancel => "batch_cancel",
            ComplianceKind::DuplicateOrder => "duplicate_order",
            ComplianceKind::ConfigChange => "config_change",
            ComplianceKind::StatsSnapshot => "stats_snapshot",
        }
    }
}

/// 一条合规记录：与 `Trade` / `Order` 一样一行 JSON，字段固定便于机读。
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ComplianceEntry {
    pub ts: NaiveDateTime,
    pub kind: ComplianceKind,
    /// 账户名；模拟盘为 `None`（写入 `paper` 目录）。
    pub account: Option<String>,
    /// `paper` / `ctp`。
    pub mode: String,
    /// 相关合约（连接事件等无合约时为 `None`）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instrument: Option<String>,
    /// 结构化代码：本地为 `RiskRejectCode`，柜台为 CTP `error_id`。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    /// 错误/事件来源：`local_risk`（本地风控）、`ctp`（柜台/交易所回报）、
    /// `app`（配置变更）。老日志没有该字段，读取时为 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    pub message: String,
}

/// 把 CTP 的 `"{error_id}: {msg}"` 拆成 (错误码, 错误原文)。
///
/// 只在前缀是纯数字时认作错误码，避免把普通文本误判为代码。
pub fn split_ctp_error(message: &str) -> (Option<String>, String) {
    if let Some((head, tail)) = message.split_once(':') {
        let head = head.trim();
        if !head.is_empty() && head.len() <= 8 && head.chars().all(|c| c.is_ascii_digit()) {
            return (Some(head.to_string()), tail.trim_start().to_string());
        }
    }
    (None, message.to_string())
}

/// 记录一条配置/阈值变更到 `<root>/system/<YYYYMMDD>.jsonl`。
///
/// 独立于交易会话：设置页保存配置时即可留痕，无需等到下一次报单。
pub fn record_config_change(
    root: &Path,
    message: impl Into<String>,
    ts: NaiveDateTime,
) -> AppResult<PathBuf> {
    let dir = root.join("system");
    let path = jsonl_day_path(&dir, ts.date());
    let entry = ComplianceEntry {
        ts,
        kind: ComplianceKind::ConfigChange,
        account: None,
        mode: "app".into(),
        instrument: None,
        code: None,
        source: Some("app".into()),
        message: message.into(),
    };
    append_jsonl(&path, &serde_json::to_string(&entry)?)?;
    Ok(path)
}

/// 合规日志写入器：按事件时间切日文件，只追加。
pub struct ComplianceJournal {
    dir: PathBuf,
    /// 已创建目录的日期：跨日时重新建目录（同日只建一次）。
    day: Option<NaiveDate>,
    written: usize,
}

impl ComplianceJournal {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        ComplianceJournal {
            dir: dir.into(),
            day: None,
            written: 0,
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn written(&self) -> usize {
        self.written
    }

    /// 追加一条记录；写盘失败由调用方决定是否降级（不应影响交易主流程）。
    pub fn record(&mut self, entry: &ComplianceEntry) -> AppResult<()> {
        let day = entry.ts.date();
        self.day = Some(day);
        let path = jsonl_day_path(&self.dir, day);
        append_jsonl(&path, &serde_json::to_string(entry)?)?;
        self.written += 1;
        Ok(())
    }
}

/* --------------------------- 只读查询与导出 --------------------------- */

/// 列出有合规日志的账户目录与交易日（倒序）；目录不存在时返回空列表。
pub fn compliance_index(root: &Path) -> AppResult<Vec<JournalArchive>> {
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        // 还没产生过合规日志：空索引比报错有用。
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        if !entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            continue;
        }
        // 与成交/委托流水同一套扫描口径：只认 `<YYYYMMDD>.jsonl`，倒序。
        let days: Vec<String> = jsonl_days(&entry.path())?
            .into_iter()
            .map(|d| d.format("%Y-%m-%d").to_string())
            .collect();
        if days.is_empty() {
            continue;
        }
        out.push(JournalArchive {
            name: entry.file_name().to_string_lossy().to_string(),
            days,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// 读某账户某交易日的合规记录（时间正序）；损坏行直接跳过。
pub fn read_day(root: &Path, account: &str, day: NaiveDate) -> AppResult<Vec<ComplianceEntry>> {
    read_jsonl(&jsonl_day_path(&root.join(account), day))
}

/// 导出 CSV（带 UTF-8 BOM，Excel 直接打开不乱码），返回写出的文件路径。
///
/// 先写 `.tmp` 再改名：导出中断不会留下半个 CSV 被当成证据。
pub fn export_csv(
    root: &Path,
    account: &str,
    day: NaiveDate,
    out_dir: &Path,
) -> AppResult<PathBuf> {
    let entries = read_day(root, account, day)?;
    std::fs::create_dir_all(out_dir)?;
    let path = out_dir.join(format!(
        "compliance-{}-{}.csv",
        account,
        day.format("%Y%m%d")
    ));
    let mut text = String::from('\u{feff}');
    text.push_str("时间,类型,账户,模式,合约,代码,来源,说明\n");
    for entry in &entries {
        let columns = [
            entry.ts.format("%Y-%m-%d %H:%M:%S%.3f").to_string(),
            entry.kind.as_str().to_string(),
            entry.account.clone().unwrap_or_default(),
            entry.mode.clone(),
            entry.instrument.clone().unwrap_or_default(),
            entry.code.clone().unwrap_or_default(),
            entry.source.clone().unwrap_or_default(),
            entry.message.clone(),
        ];
        let line: Vec<String> = columns.iter().map(|c| csv_escape(c)).collect();
        text.push_str(&line.join(","));
        text.push('\n');
    }
    let tmp = path.with_extension("csv.tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, &path)?;
    Ok(path)
}

/// CSV 转义：含逗号/引号/换行时整体加引号，内部引号双写。
pub(crate) fn csv_escape(value: &str) -> String {
    if value.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(ts: &str, kind: ComplianceKind) -> ComplianceEntry {
        ComplianceEntry {
            ts: NaiveDateTime::parse_from_str(ts, "%Y-%m-%d %H:%M:%S").unwrap(),
            kind,
            account: Some("simnow".into()),
            mode: "ctp".into(),
            instrument: Some("SHFE.rb2601".into()),
            code: Some("order_too_large".into()),
            source: Some("local_risk".into()),
            message: "单笔 120 手超过上限 100".into(),
        }
    }

    #[test]
    fn splits_ctp_error_code_and_text() {
        assert_eq!(
            split_ctp_error("50: 资金不足"),
            (Some("50".into()), "资金不足".into())
        );
        assert_eq!(
            split_ctp_error("(无错误码) 普通文本"),
            (None, "(无错误码) 普通文本".into())
        );
        assert_eq!(split_ctp_error("abc: x"), (None, "abc: x".into()));
    }

    #[test]
    fn appends_jsonl_and_splits_by_day() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("compliance");
        let mut journal = ComplianceJournal::new(&root);
        journal
            .record(&entry("2026-11-23 09:30:00", ComplianceKind::RiskReject))
            .unwrap();
        journal
            .record(&entry("2026-11-23 09:31:00", ComplianceKind::RiskWarn))
            .unwrap();
        journal
            .record(&entry("2026-11-24 09:30:00", ComplianceKind::ConnEvent))
            .unwrap();

        let day1 = std::fs::read_to_string(root.join("20261123.jsonl")).unwrap();
        assert_eq!(day1.lines().count(), 2, "同日记录写同一文件");
        let day2 = std::fs::read_to_string(root.join("20261124.jsonl")).unwrap();
        assert_eq!(day2.lines().count(), 1, "跨日切新文件");

        let first: ComplianceEntry = serde_json::from_str(day1.lines().next().unwrap()).unwrap();
        assert_eq!(first.kind, ComplianceKind::RiskReject);
        assert_eq!(first.code.as_deref(), Some("order_too_large"));
        assert_eq!(journal.written(), 3);
    }

    #[test]
    fn index_read_and_csv_export_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("compliance");
        let account = "simnow-1fda44f9";
        let mut journal = ComplianceJournal::new(root.join(account));
        journal
            .record(&entry("2026-11-23 09:30:00", ComplianceKind::RiskReject))
            .unwrap();
        let mut with_comma = entry("2026-11-23 09:31:00", ComplianceKind::ConnEvent);
        with_comma.message = "断开, reason=4097".into();
        journal.record(&with_comma).unwrap();

        let index = compliance_index(&root).unwrap();
        assert_eq!(index.len(), 1);
        assert_eq!(index[0].name, account);
        assert_eq!(index[0].days, vec!["2026-11-23".to_string()]);

        let day = NaiveDate::from_ymd_opt(2026, 11, 23).unwrap();
        let rows = read_day(&root, account, day).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].kind, ComplianceKind::ConnEvent);
        // 没有的交易日返回空，不报错。
        let missing = NaiveDate::from_ymd_opt(2026, 11, 24).unwrap();
        assert!(read_day(&root, account, missing).unwrap().is_empty());

        let csv = export_csv(&root, account, day, &dir.path().join("output")).unwrap();
        let text = std::fs::read_to_string(&csv).unwrap();
        assert!(text.starts_with('\u{feff}'), "CSV 需带 BOM，Excel 才不乱码");
        assert!(text.contains("时间,类型,账户,模式,合约,代码,来源,说明"));
        assert!(text.contains("risk_reject"), "{text}");
        assert!(
            text.contains("\"断开, reason=4097\""),
            "含逗号的字段必须加引号：{text}"
        );
        assert!(!csv.with_extension("csv.tmp").exists(), "临时文件应已改名");
    }

    #[test]
    fn missing_root_returns_empty_index() {
        let dir = tempfile::tempdir().unwrap();
        let index = compliance_index(&dir.path().join("compliance")).unwrap();
        assert!(index.is_empty());
    }
}
