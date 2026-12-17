//! 群组审计日志：请求原文、分配结果、拒绝原因、子单映射与终态，追加写 JSONL。
//!
//! 目录：`<root>/group-orders/<YYYYMMDD>.jsonl`，一行一次父单进度快照。
//! 父单只存在于编排层与这里：子单靠 `group_tag` 归集，重启后按未终结父单
//! 标记「待人工核对」，不自动重发（架构方案 §5.6）。

use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;

use serde::Serialize;
use yixin_core::group::GroupOrderRequest;
use yixin_scope_app::{GroupChildOrder, GroupOrderState, GroupProgress, RejectedAccount};

/// 群组审计日志写入器：一次构造长期复用，线程安全由文件追加语义保证。
pub struct GroupJournal {
    root: PathBuf,
}

/// 单条审计记录：保留请求原文，便于事后完整还原一次群组下单。
#[derive(Serialize)]
struct Record<'a> {
    /// 写入时刻（RFC3339，本地时区）。
    ts: String,
    group_tag: &'a str,
    state: GroupOrderState,
    total_qty: i64,
    filled_qty: i64,
    request: &'a GroupOrderRequest,
    children: &'a [GroupChildOrder],
    rejected: &'a [RejectedAccount],
}

impl GroupJournal {
    /// `root` 为日志根目录（通常是 `logs/`），本模块自行追加 `group-orders/`。
    pub fn new(root: impl Into<PathBuf>) -> Self {
        GroupJournal { root: root.into() }
    }

    /// 追加一条父单进度；返回写入的文件路径。
    ///
    /// 写失败只返回错误，不影响已提交的子单：审计失败不能回滚交易。
    pub fn record(
        &self,
        request: &GroupOrderRequest,
        progress: &GroupProgress,
    ) -> Result<PathBuf, String> {
        let dir = self.root.join("group-orders");
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("创建群组审计目录失败 {}：{e}", dir.display()))?;
        let path = dir.join(format!("{}.jsonl", chrono::Local::now().format("%Y%m%d")));
        let record = Record {
            ts: chrono::Local::now().to_rfc3339(),
            group_tag: &progress.group_tag,
            state: progress.state,
            total_qty: progress.total_qty,
            filled_qty: progress.filled_qty,
            request,
            children: &progress.children,
            rejected: &progress.rejected,
        };
        let line =
            serde_json::to_string(&record).map_err(|e| format!("群组审计序列化失败：{e}"))?;
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|e| format!("打开群组审计文件失败 {}：{e}", path.display()))?;
        writeln!(file, "{line}")
            .map_err(|e| format!("写入群组审计失败 {}：{e}", path.display()))?;
        Ok(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yixin_core::group::{AllocationPolicy, GroupOrderRequest};
    use yixin_core::{AccountId, Direction, Offset, OrderType};

    fn request() -> GroupOrderRequest {
        GroupOrderRequest {
            instrument: "SHFE.rb2601".parse().unwrap(),
            direction: Direction::Buy,
            offset: Offset::Open,
            price: None,
            order_type: OrderType::Market,
            accounts: vec![AccountId::new("alpha").unwrap()],
            policy: AllocationPolicy::EqualLots,
            total_qty: Some(1),
            per_account: None,
            target_positions: None,
            group_tag: "grp-journal".into(),
        }
    }

    fn progress() -> GroupProgress {
        GroupProgress {
            group_tag: "grp-journal".into(),
            state: GroupOrderState::Working,
            total_qty: 1,
            filled_qty: 0,
            children: Vec::new(),
            rejected: Vec::new(),
        }
    }

    #[test]
    fn 追加写保留请求原文且可逐行解析() {
        let root = std::env::temp_dir().join(format!(
            "yixin-group-journal-{}-{}",
            std::process::id(),
            chrono::Local::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let journal = GroupJournal::new(&root);
        let req = request();
        let path = journal.record(&req, &progress()).unwrap();
        journal.record(&req, &progress()).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "每次进度一行，追加而不覆盖");
        let first: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(first["group_tag"], "grp-journal");
        assert_eq!(first["state"], "working");
        assert_eq!(first["request"]["instrument"], "SHFE.rb2601");
        assert_eq!(first["request"]["policy"]["kind"], "equal_lots");
        std::fs::remove_dir_all(&root).ok();
    }
}
