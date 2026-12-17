//! 策略实例配置持久化：`config/instances.json` 的读写与启动恢复。
//!
//! 会话停止后实例配置仍在磁盘上：下次启动会话时逐条恢复（单条失败只告警
//! 不阻断），add/remove/enable/set_params 成功后整表覆写。

use std::path::Path;
use std::sync::Arc;

use yixin_scope_app::dto::StrategyInstanceSpec;
use yixin_scope_app::error::{AppError, AppResult};
use yixin_scope_app::modules::StrategyFactoryRegistry;
use yixin_scope_app::paths::AppPaths;
use yixin_data::InstrumentSpecs;

use crate::trading::TradingService;

/// 已保存的实例配置；文件缺失或损坏时返回空表。
pub fn load_instance_specs(file: &Path) -> Vec<StrategyInstanceSpec> {
    std::fs::read_to_string(file)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// 把实例配置整表写入磁盘（pretty JSON，覆盖旧文件）。
pub fn save_instance_specs(file: &Path, specs: &[StrategyInstanceSpec]) -> AppResult<()> {
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).map_err(|e| io_ctx("创建配置目录失败", e))?;
    }
    let json = serde_json::to_string_pretty(specs)?;
    std::fs::write(file, json).map_err(|e| io_ctx("写入实例配置失败", e))?;
    Ok(())
}

/// 带 action 上下文的 IO 错误：报错里说明是哪一步失败。
fn io_ctx(action: &str, e: std::io::Error) -> AppError {
    AppError::Io(std::io::Error::new(e.kind(), format!("{action}: {e}")))
}

impl TradingService {
    /// 会话启动时恢复持久化实例：逐条尝试，单条失败只告警不阻断。
    ///
    /// 持仓恢复无需额外动作：paper 会话由 PositionStore 恢复快照，CTP 由柜台
    /// 查询同步；脚本内部指标状态按历史数据重新预热。
    pub fn restore_instances(
        &self,
        file: &Path,
        registry: &StrategyFactoryRegistry,
        specs: Arc<InstrumentSpecs>,
        paths: &AppPaths,
    ) {
        let Ok(text) = std::fs::read_to_string(file) else {
            return;
        };
        let Ok(specs_list) = serde_json::from_str::<Vec<StrategyInstanceSpec>>(&text) else {
            tracing::warn!("instances.json 解析失败，跳过策略实例恢复");
            return;
        };
        for spec in specs_list {
            // 转换护栏：原生策略必须先通过等价性对比（`yixin-scope compare`），
            // 否则不允许进入实盘清单——恢复时按「未通过」跳过并留下告警。
            if let Err(e) = crate::equivalence::ensure_allowed(paths, &spec.strategy) {
                tracing::warn!(instance = %spec.name, error = %e, "原生策略未通过等价性对比，跳过恢复");
                continue;
            }
            // 与回测共用同一构建实现，保证「回测里怎么跑、实盘就怎么跑」；
            // 实例合约取清单第一个，脚本策略会按自己的腿位定义取合约。
            let instrument = spec.instruments.first().cloned().unwrap_or_default();
            match registry.build(&spec.strategy, &instrument, &spec.params, paths) {
                Ok(strategy) => {
                    if let Err(e) = self.add_instance(spec.clone(), specs.clone(), strategy) {
                        tracing::warn!(instance = %spec.name, error = %e, "恢复策略实例失败");
                    } else {
                        tracing::info!(instance = %spec.name, "已恢复策略实例");
                    }
                }
                Err(e) => {
                    tracing::warn!(instance = %spec.name, error = %e, "编译持久化实例策略失败")
                }
            }
        }
    }
}
