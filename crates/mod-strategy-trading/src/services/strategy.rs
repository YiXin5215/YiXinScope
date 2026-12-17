//! 策略脚本管理：工作副本 + 不可覆盖的历史版本。

use std::collections::HashMap;
use std::path::PathBuf;

use sha2::{Digest, Sha256};
use yixin_core::ParamValue;
use yixin_strategy::ScriptStrategy;

use yixin_scope_app::dto::{ScriptParamSpec, StrategyInfo, StrategyVersion};
use yixin_scope_app::error::{AppError, AppResult};
use yixin_scope_app::paths::AppPaths;

/* ------------------------------ 策略管理 ------------------------------ */

pub struct StrategyService {
    paths: AppPaths,
}

impl StrategyService {
    pub fn new(paths: AppPaths) -> Self {
        StrategyService { paths }
    }

    pub fn list(&self) -> AppResult<Vec<StrategyInfo>> {
        let dir = self.paths.strategies_dir();
        let mut out = Vec::new();
        if !dir.is_dir() {
            return Ok(out);
        }
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("rhai") {
                continue;
            }
            let name = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or_default()
                .to_string();
            out.push(StrategyInfo {
                name,
                path: path.display().to_string(),
                bytes: entry.metadata().map(|m| m.len() as usize).unwrap_or(0),
            });
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    pub fn source(&self, name: &str) -> AppResult<String> {
        let path = self.paths.strategy_file(name);
        std::fs::read_to_string(&path)
            .map_err(|e| AppError::Config(format!("读取策略 {} 失败: {e}", path.display())))
    }

    /// 脚本顶层 `params` 的数值默认值：回测/实例表单据此预填参数输入框。
    pub fn param_defaults(&self, name: &str) -> AppResult<HashMap<String, f64>> {
        yixin_strategy::script_param_defaults(&self.source(name)?)
            .map_err(|e| AppError::Config(format!("解析策略 {name} 参数失败: {e}")))
    }

    /// 脚本顶层 `params` 的完整声明（名称、类型、默认值）：参数表单据此选控件。
    pub fn param_schema(&self, name: &str) -> AppResult<Vec<ScriptParamSpec>> {
        let schema = yixin_strategy::script_param_schema(&self.source(name)?)
            .map_err(|e| AppError::Config(format!("解析策略 {name} 参数失败: {e}")))?;
        Ok(schema
            .into_iter()
            .map(|p| ScriptParamSpec {
                name: p.name,
                kind: match p.kind {
                    yixin_strategy::ParamKind::Number => "number".to_string(),
                    yixin_strategy::ParamKind::Text => "text".to_string(),
                },
                default_number: p.default_number,
                default_text: p.default_text,
            })
            .collect())
    }

    /// 保存前必须编译通过，避免把语法错误写进磁盘；保存即生成一个不覆盖的历史版本。
    pub fn save(&self, name: &str, source: &str) -> AppResult<StrategyVersion> {
        ScriptStrategy::new(name, source, HashMap::new())?;
        std::fs::create_dir_all(self.paths.strategies_dir())?;
        std::fs::write(self.paths.strategy_file(name), source)?;
        self.snapshot(name, source)
    }

    pub fn load(
        &self,
        name: &str,
        params: HashMap<String, ParamValue>,
    ) -> AppResult<ScriptStrategy> {
        let source = self.source(name)?;
        Ok(ScriptStrategy::new(name, source, params)?)
    }

    /// 当前工作副本的源码 sha256。
    pub fn source_hash(&self, name: &str) -> AppResult<String> {
        Ok(sha256_hex(&self.source(name)?))
    }

    /// 列出某策略的全部历史版本（按版本号升序）。
    pub fn list_versions(&self, name: &str) -> AppResult<Vec<StrategyVersion>> {
        let dir = self.paths.strategy_versions_dir(name);
        let mut out = Vec::new();
        if !dir.is_dir() {
            return Ok(out);
        }
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("rhai") {
                continue;
            }
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or_default()
                .to_string();
            let Ok(version) = stem.parse::<u64>() else {
                continue;
            };
            let source = std::fs::read_to_string(&path)?;
            let created_at = entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .map(|t| chrono::DateTime::<chrono::Utc>::from(t).to_rfc3339())
                .unwrap_or_default();
            out.push(StrategyVersion {
                name: name.to_string(),
                version,
                sha256: sha256_hex(&source),
                created_at,
                bytes: source.len(),
            });
        }
        out.sort_by_key(|v| v.version);
        Ok(out)
    }

    /// 读取某个历史版本的源码。
    pub fn read_version(&self, name: &str, version: u64) -> AppResult<String> {
        let file = self.version_file(name, version);
        std::fs::read_to_string(&file).map_err(|e| {
            AppError::Config(format!(
                "读取策略 {} 版本 {version} 失败: {e}",
                file.display()
            ))
        })
    }

    /// 回滚到某个历史版本：恢复工作副本，并生成一个新版本（历史不丢失）。
    pub fn rollback(&self, name: &str, version: u64) -> AppResult<StrategyVersion> {
        let source = self.read_version(name, version)?;
        ScriptStrategy::new(name, &source, HashMap::new())?;
        std::fs::write(self.paths.strategy_file(name), &source)?;
        self.snapshot(name, &source)
    }

    /// 写入版本快照，返回新版本信息。
    fn snapshot(&self, name: &str, source: &str) -> AppResult<StrategyVersion> {
        let version = self.next_version(name)?;
        let dir = self.paths.strategy_versions_dir(name);
        std::fs::create_dir_all(&dir)?;
        let file = self.version_file(name, version);
        std::fs::write(&file, source)?;
        Ok(StrategyVersion {
            name: name.to_string(),
            version,
            sha256: sha256_hex(source),
            created_at: chrono::Local::now().to_rfc3339(),
            bytes: source.len(),
        })
    }

    fn version_file(&self, name: &str, version: u64) -> PathBuf {
        self.paths
            .strategy_versions_dir(name)
            .join(format!("{version:08}.rhai"))
    }

    /// 下一个版本号 = 现有最大版本号 + 1。
    fn next_version(&self, name: &str) -> AppResult<u64> {
        let dir = self.paths.strategy_versions_dir(name);
        let mut max = 0u64;
        if dir.is_dir() {
            for entry in std::fs::read_dir(&dir)? {
                let entry = entry?;
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("rhai") {
                    continue;
                }
                if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                    if let Ok(n) = stem.parse::<u64>() {
                        max = max.max(n);
                    }
                }
            }
        }
        Ok(max + 1)
    }
}

/// 计算字符串的 sha256 十六进制摘要。
pub(super) fn sha256_hex(data: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data.as_bytes());
    let digest = hasher.finalize();
    let mut s = String::with_capacity(64);
    for b in digest {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCRIPT_V1: &str = r#"
let params = #{ lots: 1 };
fn on_bar(ctx, bar) {
    if bar.close > 3000.0 { ctx.buy("SHFE.rb2601", params.lots); }
}
"#;
    const SCRIPT_V2: &str = r#"
let params = #{ lots: 2 };
fn on_bar(ctx, bar) {
    if bar.close > 3100.0 { ctx.buy("SHFE.rb2601", params.lots); }
}
"#;

    #[test]
    fn save_creates_version_and_keeps_working_copy() {
        let tmp = tempfile::tempdir().unwrap();
        let svc = StrategyService::new(AppPaths::new(tmp.path()));

        let v1 = svc.save("trend", SCRIPT_V1).unwrap();
        assert_eq!(v1.version, 1);
        assert_eq!(v1.sha256, sha256_hex(SCRIPT_V1));
        assert_eq!(svc.source("trend").unwrap(), SCRIPT_V1);
        assert_eq!(svc.source_hash("trend").unwrap(), sha256_hex(SCRIPT_V1));
        assert!(tmp.path().join("versions/trend/00000001.rhai").is_file());
    }

    #[test]
    fn save_increments_versions_without_overwrite() {
        let tmp = tempfile::tempdir().unwrap();
        let svc = StrategyService::new(AppPaths::new(tmp.path()));

        let v1 = svc.save("trend", SCRIPT_V1).unwrap();
        let v2 = svc.save("trend", SCRIPT_V2).unwrap();
        assert_eq!((v1.version, v2.version), (1, 2));

        let versions = svc.list_versions("trend").unwrap();
        assert_eq!(versions.len(), 2);
        assert_eq!(versions[0].sha256, sha256_hex(SCRIPT_V1));
        assert_eq!(versions[1].sha256, sha256_hex(SCRIPT_V2));
        // 旧版本快照未被覆盖。
        assert_eq!(svc.read_version("trend", 1).unwrap(), SCRIPT_V1);
        assert_eq!(svc.read_version("trend", 2).unwrap(), SCRIPT_V2);
        assert_eq!(svc.source("trend").unwrap(), SCRIPT_V2);
    }

    #[test]
    fn rollback_restores_working_copy_and_creates_new_version() {
        let tmp = tempfile::tempdir().unwrap();
        let svc = StrategyService::new(AppPaths::new(tmp.path()));

        svc.save("trend", SCRIPT_V1).unwrap();
        svc.save("trend", SCRIPT_V2).unwrap();

        let rolled = svc.rollback("trend", 1).unwrap();
        assert_eq!(rolled.version, 3);
        assert_eq!(rolled.sha256, sha256_hex(SCRIPT_V1));
        assert_eq!(svc.source("trend").unwrap(), SCRIPT_V1);
        // 历史版本完整保留。
        assert_eq!(svc.list_versions("trend").unwrap().len(), 3);
        assert_eq!(svc.read_version("trend", 2).unwrap(), SCRIPT_V2);
    }
}
