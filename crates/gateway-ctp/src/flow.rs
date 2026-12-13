//! CTP 流目录维护。
//!
//! CTP 会把收到的回报写进流文件（`.con`），登录时再重放一遍：行情流会把
//! 几天前的 tick 灌进当前会话（界面价格、成交量来回跳），私有流会重复推送
//! 旧委托/成交。因此每个会话启动前把旧流归档，让 SDK 从空目录开始。

use std::path::{Path, PathBuf};

/// 归档目录名里的时间戳格式。
const STAMP: &str = "%Y%m%d%H%M%S";
/// 保留的归档份数：够排查上一次会话，又不会无限堆积。
const KEEP_ARCHIVES: usize = 2;

/// 会话启动前轮换流目录：已有目录改名为 `<名>.old-<时间戳>`，再建一个空目录。
///
/// 归档失败（例如旧文件仍被占用）只告警并沿用旧目录，不阻塞本次连接——
/// 重放的旧 tick 还有网关侧的时效过滤兜底。
pub fn rotate(path: &str) -> std::io::Result<()> {
    let dir = Path::new(path);
    if dir.exists() {
        let name = dir.file_name().and_then(|n| n.to_str()).unwrap_or("flow");
        let stamp = chrono::Local::now().format(STAMP);
        let archive = dir.with_file_name(format!("{name}.old-{stamp}"));
        match std::fs::rename(dir, &archive) {
            Ok(()) => {
                tracing::info!(
                    path,
                    archive = %archive.display(),
                    "CTP 流目录已轮换，旧流不会重放"
                );
                prune(dir.parent(), name);
            }
            Err(e) => tracing::warn!(
                path,
                error = %e,
                "归档 CTP 流目录失败（可能仍被占用），沿用旧流目录"
            ),
        }
    }
    std::fs::create_dir_all(dir)
}

/// 只保留最近 [`KEEP_ARCHIVES`] 份归档；目录名带时间戳，按名字排序即按时间排序。
fn prune(parent: Option<&Path>, name: &str) {
    let Some(parent) = parent else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(parent) else {
        return;
    };
    let prefix = format!("{name}.old-");
    let mut archives: Vec<PathBuf> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(&prefix))
        })
        .collect();
    if archives.len() <= KEEP_ARCHIVES {
        return;
    }
    archives.sort();
    let excess = archives.len() - KEEP_ARCHIVES;
    for old in archives.into_iter().take(excess) {
        match std::fs::remove_dir_all(&old) {
            Ok(()) => tracing::debug!(archive = %old.display(), "已清理旧流归档"),
            Err(e) => tracing::debug!(
                archive = %old.display(),
                error = %e,
                "清理旧流归档失败"
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotate_archives_existing_and_creates_empty() {
        let root = std::env::temp_dir().join(format!("rt-flow-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join("acct");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("Private.con"), b"old").unwrap();

        rotate(dir.to_str().unwrap()).unwrap();
        // 新目录为空，旧流已移走。
        assert!(dir.exists());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        let archived = std::fs::read_dir(&root)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with("acct.old-"))
            .count();
        assert_eq!(archived, 1);

        // 目录不存在时直接创建，不报错。
        let fresh = root.join("fresh");
        rotate(fresh.to_str().unwrap()).unwrap();
        assert!(fresh.exists());
        let _ = std::fs::remove_dir_all(&root);
    }
}
