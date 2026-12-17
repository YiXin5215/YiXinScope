//! 交易归档与合规日志（只读查询与导出）。

use tauri::State;
use yixin_scope_mod_strategy_trading::journal_index as scan_journal_index;

use crate::state::{err, AppState};

/* --------------------- 交易归档（只读查询） --------------------- */

/// 账户名虽只来自下拉，仍按不可信输入处理：拼路径前挡住目录穿越。
fn account_dir_of(state: &AppState, account: &str) -> Result<std::path::PathBuf, String> {
    let name = account.trim();
    if name.is_empty() {
        return Err("请先选择账户".to_string());
    }
    if name.contains('/') || name.contains('\\') || name == "." || name == ".." {
        return Err(format!("账户名非法：{name}"));
    }
    Ok(state.paths.orders_dir().join(name))
}

fn parse_day(day: &str) -> Result<chrono::NaiveDate, String> {
    chrono::NaiveDate::parse_from_str(day.trim(), "%Y-%m-%d")
        .map_err(|_| format!("交易日格式应为 YYYY-MM-DD：{day}"))
}

/// 只回时间轴尾部：一天几百行时前端没必要全收。
fn tail<T>(mut items: Vec<T>, limit: Option<usize>) -> Vec<T> {
    let limit = limit.unwrap_or(500).clamp(1, 5_000);
    if items.len() > limit {
        items.drain(0..items.len() - limit);
    }
    items
}

/// 列出有交易归档的账户与交易日（成交明细 ∪ 委托事件）。
///
/// 直接读盘：会话未运行也能查历史，不依赖 `TradingService` 是否在位。
#[tauri::command]
pub(crate) fn journal_index(
    state: State<'_, AppState>,
) -> Result<Vec<yixin_scope_mod_strategy_trading::JournalArchive>, String> {
    scan_journal_index(&state.paths.orders_dir()).map_err(err)
}

/// 某账户某交易日的成交明细（成交时间正序，最多 `limit` 条）。
#[tauri::command]
pub(crate) fn trade_journal(
    state: State<'_, AppState>,
    account: String,
    day: String,
    limit: Option<usize>,
) -> Result<Vec<yixin_core::Trade>, String> {
    let dir = account_dir_of(&state, &account)?;
    let day = parse_day(&day)?;
    let trades =
        yixin_scope_mod_strategy_trading::TradeJournal::read_day(&dir, day).map_err(err)?;
    Ok(tail(trades, limit))
}

/// 某账户某交易日的委托事件（观测时间正序，最多 `limit` 条）。
#[tauri::command]
pub(crate) fn order_journal(
    state: State<'_, AppState>,
    account: String,
    day: String,
    limit: Option<usize>,
) -> Result<Vec<yixin_scope_mod_strategy_trading::OrderEvent>, String> {
    let dir = account_dir_of(&state, &account)?.join("journal");
    let day = parse_day(&day)?;
    let events =
        yixin_scope_mod_strategy_trading::OrderJournal::read_day(&dir, day).map_err(err)?;
    Ok(tail(events, limit))
}

/// 导出某账户某交易日的成交明细 CSV（写到 `output/`），返回文件路径。
#[tauri::command]
pub(crate) fn trade_journal_export(
    state: State<'_, AppState>,
    account: String,
    day: String,
) -> Result<String, String> {
    let dir = account_dir_of(&state, &account)?;
    let day = parse_day(&day)?;
    let specs = state.specs();
    let path = yixin_scope_mod_strategy_trading::TradeJournal::export_day_csv(
        &dir,
        day,
        account.trim(),
        &state.paths.output_dir(),
        |instrument| {
            instrument
                .parse::<yixin_core::InstrumentId>()
                .map(|id| specs.tick_size(&id))
                .unwrap_or(1.0)
        },
    )
    .map_err(err)?;
    Ok(path.display().to_string())
}

/// 导出某账户某交易日的委托事件 CSV（写到 `output/`），返回文件路径。
#[tauri::command]
pub(crate) fn order_journal_export(
    state: State<'_, AppState>,
    account: String,
    day: String,
) -> Result<String, String> {
    let dir = account_dir_of(&state, &account)?.join("journal");
    let day = parse_day(&day)?;
    let specs = state.specs();
    let path = yixin_scope_mod_strategy_trading::OrderJournal::export_day_csv(
        &dir,
        day,
        account.trim(),
        &state.paths.output_dir(),
        |instrument| {
            instrument
                .parse::<yixin_core::InstrumentId>()
                .map(|id| specs.tick_size(&id))
                .unwrap_or(1.0)
        },
    )
    .map_err(err)?;
    Ok(path.display().to_string())
}

/* --------------------- 合规日志（只读查询与导出） --------------------- */

/// 合规日志根目录：`logs/compliance/`。
fn compliance_root(state: &AppState) -> std::path::PathBuf {
    state.paths.logs_dir().join("compliance")
}

/// 账户目录名虽只来自下拉，仍按不可信输入处理：拼路径前挡住目录穿越。
fn check_compliance_account(account: &str) -> Result<(), String> {
    let name = account.trim();
    if name.is_empty() {
        return Err("请先选择账户".to_string());
    }
    if name.contains('/') || name.contains('\\') || name == "." || name == ".." {
        return Err(format!("账户名非法：{name}"));
    }
    Ok(())
}

/// 有合规日志的账户与交易日（会话未运行也可查）。
#[tauri::command]
pub(crate) fn compliance_index(
    state: State<'_, AppState>,
) -> Result<Vec<yixin_scope_mod_strategy_trading::JournalArchive>, String> {
    yixin_scope_mod_strategy_trading::compliance::compliance_index(&compliance_root(&state))
        .map_err(err)
}

/// 某账户某交易日的合规记录（时间正序，最多 `limit` 条）。
#[tauri::command]
pub(crate) fn compliance_day(
    state: State<'_, AppState>,
    account: String,
    day: String,
    limit: Option<usize>,
) -> Result<Vec<yixin_scope_mod_strategy_trading::ComplianceEntry>, String> {
    check_compliance_account(&account)?;
    let day = parse_day(&day)?;
    let entries = yixin_scope_mod_strategy_trading::compliance::read_day(
        &compliance_root(&state),
        account.trim(),
        day,
    )
    .map_err(err)?;
    Ok(tail(entries, limit))
}

/// 导出某账户某交易日的合规日志为 CSV（写到 `output/`），返回文件路径。
#[tauri::command]
pub(crate) fn compliance_export(
    state: State<'_, AppState>,
    account: String,
    day: String,
) -> Result<String, String> {
    check_compliance_account(&account)?;
    let day = parse_day(&day)?;
    let path = yixin_scope_mod_strategy_trading::compliance::export_csv(
        &compliance_root(&state),
        account.trim(),
        day,
        &state.paths.output_dir(),
    )
    .map_err(err)?;
    Ok(path.display().to_string())
}
