//! 应用配置：读取与保存 `config/app.toml`。

use std::path::Path;

use tauri::State;
use yixin_scope_app::AppConfig;
use yixin_scope_risk::RiskLimits;

use crate::state::{err, AppState};

#[tauri::command]
pub(crate) fn load_config(state: State<'_, AppState>) -> AppConfig {
    state.config()
}

#[tauri::command]
pub(crate) fn save_config(state: State<'_, AppState>, config: AppConfig) -> Result<(), String> {
    let previous = state.config();
    config.save(state.paths.app_config_file()).map_err(err)?;
    // 同步内存配置与数据中枢（数据根目录可能变化）。
    state.apply_config(&config);
    // 风控阈值变更留痕：写进合规日志，便于事后追溯「谁在何时改了阈值」。
    audit_risk_change(
        &state.paths.logs_dir().join("compliance"),
        &previous.risk,
        &config.risk,
    );
    Ok(())
}

/// 比较前后风控阈值，有变化就记一条配置变更（F-TH-01）。
fn audit_risk_change(root: &Path, old: &RiskLimits, new: &RiskLimits) {
    let mut changes: Vec<String> = Vec::new();
    macro_rules! diff {
        ($field:ident, $label:literal) => {
            if old.$field != new.$field {
                changes.push(format!("{}: {} → {}", $label, old.$field, new.$field));
            }
        };
    }
    diff!(max_order_qty, "单笔最大手数");
    diff!(max_position_qty, "单合约持仓上限");
    diff!(max_daily_loss, "单日最大亏损");
    diff!(max_orders_per_day, "单日报单上限");
    diff!(max_cancels_per_day, "单日撤单上限");
    diff!(max_requests_per_day, "单日报撤合计上限");
    diff!(order_warn_pct, "报单预警比例");
    diff!(cancel_warn_pct, "撤单预警比例");
    diff!(total_warn_pct, "合计预警比例");
    diff!(dup_window_secs, "重复报单窗口(秒)");
    diff!(max_orders_per_sec, "每秒报单上限");
    diff!(max_cancels_per_sec, "每秒撤单上限");
    diff!(max_price_deviation_pct, "价格偏离上限");
    diff!(enforce_sessions, "交易时段校验");
    // 列表项没有 Display，单独用 Debug 拼接。
    if old.emergency_flatten_on != new.emergency_flatten_on {
        changes.push(format!(
            "熔断自动平仓项: {:?} → {:?}",
            old.emergency_flatten_on, new.emergency_flatten_on
        ));
    }
    if changes.is_empty() {
        return;
    }
    let message = format!("风控阈值变更：{}", changes.join("；"));
    if let Err(e) = yixin_scope_mod_strategy_trading::compliance::record_config_change(
        root,
        message,
        chrono::Local::now().naive_local(),
    ) {
        tracing::warn!("写风控阈值变更留痕失败：{e}");
    }
}
