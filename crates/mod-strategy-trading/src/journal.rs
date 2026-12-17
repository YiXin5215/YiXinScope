//! 成交流水落盘：按「账户 / 交易日」写 JSONL，用 `TradeID` 去重。
//!
//! 柜台断线重连后会重推当日成交，进程重启后也可能再次查询到同一笔，
//! 因此写入前要先按文件里已有的 `TradeID` 过滤，避免流水重复。

use std::collections::HashSet;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};

use chrono::NaiveDate;
use yixin_core::Trade;

use yixin_scope_app::error::AppResult;

/// 把 tick 数换算成人类可读价格并去掉多余的 0（导出 CSV 用）。
pub(crate) fn format_ticks(ticks: f64, tick_size: f64) -> String {
    let value = ticks * tick_size;
    let mut text = format!("{value:.4}");
    while text.contains('.') && text.ends_with('0') {
        text.pop();
    }
    if text.ends_with('.') {
        text.pop();
    }
    text
}

/// 读一份 JSONL：损坏行跳过，一行写入不完整不应让整天归档不可读。
///
/// 委托流水（`order_journal`）与成交流水共用：两者都是「一行一条记录」的追加文件。
pub(crate) fn read_jsonl<T: serde::de::DeserializeOwned>(path: &Path) -> AppResult<Vec<T>> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let text = std::fs::read_to_string(path)?;
    Ok(text
        .lines()
        .filter_map(|line| serde_json::from_str::<T>(line).ok())
        .collect())
}

/// 目录下 `<YYYYMMDD>.jsonl` 的交易日（倒序）。
///
/// 只认文件名能解析成日期的项，增量文件与临时文件自然被排除。
pub(crate) fn jsonl_days(dir: &Path) -> AppResult<Vec<NaiveDate>> {
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut days: Vec<NaiveDate> = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(stem) = name.to_str().and_then(|n| n.strip_suffix(".jsonl")) else {
            continue;
        };
        if let Ok(day) = NaiveDate::parse_from_str(stem, "%Y%m%d") {
            days.push(day);
        }
    }
    days.sort_unstable_by(|a, b| b.cmp(a));
    Ok(days)
}

/// 交易日 → 当日 JSONL 文件路径（`<dir>/<YYYYMMDD>.jsonl`）。
pub(crate) fn jsonl_day_path(dir: &Path, day: NaiveDate) -> PathBuf {
    dir.join(format!("{}.jsonl", day.format("%Y%m%d")))
}

/// 追加一行 JSONL；父目录不存在时自动创建。
///
/// 成交 / 委托 / 合规三类流水共用：一行一条记录、只追加；损坏行由
/// [`read_jsonl`] 在读取端跳过，写入端不做校验以免阻塞交易主流程。
pub(crate) fn append_jsonl(path: &Path, line: &str) -> AppResult<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    file.write_all(line.as_bytes())?;
    file.write_all(b"\n")?;
    Ok(())
}

/// 先写 `.tmp` 再改名：导出中断不会留下半个 CSV 被当成证据。
pub(crate) fn write_csv_atomic(path: &Path, text: &str) -> AppResult<()> {
    let tmp = path.with_extension("csv.tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

pub struct TradeJournal {
    dir: PathBuf,
    /// 当前去重集合对应的交易日；跨日时重新加载文件。
    day: Option<NaiveDate>,
    seen: HashSet<String>,
    /// 本会话新写入的笔数。
    written: usize,
}

impl TradeJournal {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        TradeJournal {
            dir: dir.into(),
            day: None,
            seen: HashSet::new(),
            written: 0,
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn written(&self) -> usize {
        self.written
    }

    /// 记录一笔成交；同一 `TradeID` 重复上报时返回 `false` 且不写盘。
    pub fn record(&mut self, trade: &Trade) -> AppResult<bool> {
        if self.day != Some(trade.trading_day) {
            self.day = Some(trade.trading_day);
            self.seen = Self::load_ids(&self.dir, trade.trading_day)?;
        }
        if self.seen.contains(&trade.id) {
            return Ok(false);
        }
        let path = jsonl_day_path(&self.dir, trade.trading_day);
        append_jsonl(&path, &serde_json::to_string(trade)?)?;
        self.seen.insert(trade.id.clone());
        self.written += 1;
        Ok(true)
    }

    /// 读取某交易日的成交明细（按落盘顺序，即成交时间正序）。
    pub fn read_day(dir: &Path, day: NaiveDate) -> AppResult<Vec<Trade>> {
        read_jsonl(&jsonl_day_path(dir, day))
    }

    /// 目录下已落盘的交易日（倒序）。
    pub fn days(dir: &Path) -> AppResult<Vec<NaiveDate>> {
        jsonl_days(dir)
    }

    /// 导出某交易日的成交明细为 CSV（带 UTF-8 BOM，Excel 可直接打开），
    /// 写到 `out_dir` 并返回文件路径。
    ///
    /// `tick_of` 把合约代码换算成最小变动价位：落盘价是 tick 整数，
    /// 导出成人类可读价格需要它；查不到时按 1.0 处理，不阻塞导出。
    pub fn export_day_csv(
        dir: &Path,
        day: NaiveDate,
        account: &str,
        out_dir: &Path,
        tick_of: impl Fn(&str) -> f64,
    ) -> AppResult<PathBuf> {
        let trades = Self::read_day(dir, day)?;
        std::fs::create_dir_all(out_dir)?;
        let path = out_dir.join(format!("trades-{account}-{}.csv", day.format("%Y%m%d")));
        let mut text = String::from('\u{feff}');
        text.push_str(
            "成交时间,账户,合约,方向,开平,成交价,数量,手续费,已实现盈亏,委托号,成交号,组合\n",
        );
        for t in &trades {
            let instrument = t.instrument.to_string();
            let columns = [
                t.ts.format("%Y-%m-%d %H:%M:%S%.3f").to_string(),
                account.to_string(),
                instrument.clone(),
                t.direction.as_str().to_string(),
                t.offset.as_str().to_string(),
                format_ticks(t.price.ticks() as f64, tick_of(&instrument)),
                t.qty.to_string(),
                t.commission.to_string(),
                t.realized_pnl.to_string(),
                t.order_id.to_string(),
                t.id.clone(),
                t.combo.clone().unwrap_or_default(),
            ];
            let line: Vec<String> = columns
                .iter()
                .map(|c| crate::compliance::csv_escape(c))
                .collect();
            text.push_str(&line.join(","));
            text.push('\n');
        }
        write_csv_atomic(&path, &text)?;
        Ok(path)
    }

    fn load_ids(dir: &Path, day: NaiveDate) -> AppResult<HashSet<String>> {
        let path = jsonl_day_path(dir, day);
        if !path.exists() {
            return Ok(HashSet::new());
        }
        let text = std::fs::read_to_string(&path)?;
        // 容忍损坏行：解析失败的那一行只是不参与去重，不影响后续写入。
        Ok(text
            .lines()
            .filter_map(|line| serde_json::from_str::<Trade>(line).ok())
            .map(|t| t.id)
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yixin_core::{Direction, InstrumentId, Money, Offset, Price};

    fn trade(id: &str, day: NaiveDate) -> Trade {
        Trade {
            id: id.to_string(),
            order_id: 1,
            instrument: InstrumentId::new("SHFE", "rb2601"),
            trading_day: day,
            direction: Direction::Buy,
            offset: Offset::Open,
            price: Price::from_f64(3500.0, 1.0),
            qty: 1,
            ts: day.and_hms_opt(9, 0, 0).unwrap(),
            commission: Money::ZERO,
            realized_pnl: Money::ZERO,
            combo: None,
            account: String::new(),
            order_ref: String::new(),
        }
    }

    #[test]
    fn duplicate_trade_id_is_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let day = NaiveDate::from_ymd_opt(2026, 11, 17).unwrap();
        let mut journal = TradeJournal::new(dir.path().join("rb"));
        assert!(journal.record(&trade("T1", day)).unwrap());
        assert!(!journal.record(&trade("T1", day)).unwrap());
        assert_eq!(journal.written(), 1);
    }

    #[test]
    fn existing_file_prevents_duplicate_after_restart() {
        let dir = tempfile::tempdir().unwrap();
        let day = NaiveDate::from_ymd_opt(2026, 11, 17).unwrap();
        let root = dir.path().join("rb");
        {
            let mut first = TradeJournal::new(&root);
            assert!(first.record(&trade("T1", day)).unwrap());
        }
        // 模拟进程重启：新实例应从文件恢复去重集合。
        let mut second = TradeJournal::new(&root);
        assert!(!second.record(&trade("T1", day)).unwrap());
        assert!(second.record(&trade("T2", day)).unwrap());
        assert_eq!(second.written(), 1);
    }
}
