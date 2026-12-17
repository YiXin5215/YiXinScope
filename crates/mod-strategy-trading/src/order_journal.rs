//! 委托流水落盘：订单状态每次迁移写一行 JSONL。
//!
//! 成交流水（`journal.rs`）只记录「已经成交的事实」，但事后复盘更常问的是
//! 「这笔单什么时候报的、什么时候撤的、为什么被拒」。柜台查询只保留当前状态，
//! 本地订单表又在内存里，进程重启即丢。这里按「观测到的状态变化」补上时间线：
//!
//! - 由 `TradingService::snapshot()` 周期调用，对比上次看到的订单快照，
//!   仅对 `(order_id, status, filled_qty)` 发生变化或首次出现的订单写盘；
//! - 同一状态重复观测不会重复写，因此高频快照轮询不会撑大文件；
//! - 记录的是**观测时间**而非交易所事件时间（CTP 回报不带统一事件时钟），
//!   用于复盘足够，不作为结算依据。
//!
//! 目录：`data/orders/journal/<账户>/<YYYYMMDD>.jsonl`。

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use chrono::{NaiveDate, NaiveDateTime};
use serde::{Deserialize, Serialize};
use yixin_core::{Order, OrderStatus};

use crate::journal::{
    append_jsonl, format_ticks, jsonl_day_path, jsonl_days, read_jsonl, write_csv_atomic,
};
use yixin_scope_app::error::AppResult;

/// 一行委托流水。
#[derive(Debug, Clone, Serialize, Deserialize, ts_rs::TS)]
pub struct OrderEvent {
    /// 观测时间（本地时区）。
    pub ts: NaiveDateTime,
    pub order_id: u64,
    pub order_ref: String,
    pub instrument: String,
    pub direction: String,
    pub offset: String,
    pub order_type: String,
    /// 委托价（tick 数，展示需乘合约 `tick_size`）；市价单为 None。
    pub price: Option<f64>,
    /// 条件单触发价（tick 数）。
    pub stop_price: Option<f64>,
    pub qty: i64,
    pub status: OrderStatus,
    pub filled_qty: i64,
    /// 成交均价（tick 数）。
    pub avg_fill_price: Option<f64>,
    pub message: Option<String>,
    /// 归属组合标签（组合脚本各腿）。
    pub combo: Option<String>,
}

/// 账户交易归档索引：委托事件与成交明细的交易日并集。
#[derive(Debug, Clone, Serialize, ts_rs::TS)]
pub struct JournalArchive {
    pub name: String,
    /// 有归档的交易日（`YYYY-MM-DD`，倒序），委托或成交任一存在即计入。
    pub days: Vec<String>,
}

impl OrderEvent {
    fn from_order(order: &Order, ts: NaiveDateTime) -> Self {
        OrderEvent {
            ts,
            order_id: order.id,
            order_ref: order.order_ref.clone(),
            instrument: order.request.instrument.to_string(),
            direction: order.request.direction.as_str().to_string(),
            offset: order.request.offset.as_str().to_string(),
            order_type: format!("{:?}", order.request.order_type).to_lowercase(),
            price: order.request.price.map(|p| p.ticks() as f64),
            stop_price: order.request.stop_price.map(|p| p.ticks() as f64),
            qty: order.request.qty,
            status: order.status,
            filled_qty: order.filled_qty,
            avg_fill_price: order.avg_fill_price.map(|p| p.ticks() as f64),
            message: order.message.clone(),
            combo: order.request.combo.clone(),
        }
    }
}

pub struct OrderJournal {
    dir: PathBuf,
    day: Option<NaiveDate>,
    /// 已写盘的状态签名：`order_id:status:filled_qty`。
    seen: HashSet<String>,
    written: usize,
}

impl OrderJournal {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        OrderJournal {
            dir: dir.into(),
            day: None,
            seen: HashSet::new(),
            written: 0,
        }
    }

    pub fn written(&self) -> usize {
        self.written
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// 对比并写入发生变化的订单；返回本次新写入的条数。
    pub fn record_changes(&mut self, orders: &[Order], now: NaiveDateTime) -> AppResult<usize> {
        let day = now.date();
        if self.day != Some(day) {
            self.day = Some(day);
            self.seen = Self::load_keys(&self.dir, day)?;
        }
        let mut new_lines = 0;
        for order in orders {
            let key = format!("{}:{:?}:{}", order.id, order.status, order.filled_qty);
            if !self.seen.insert(key) {
                continue;
            }
            let event = OrderEvent::from_order(order, now);
            let line = serde_json::to_string(&event)?;
            append_jsonl(&jsonl_day_path(&self.dir, day), &line)?;
            self.written += 1;
            new_lines += 1;
        }
        Ok(new_lines)
    }

    /// 读取某交易日的全部事件（按落盘顺序，即观测时间正序）。
    pub fn read_day(dir: &Path, day: NaiveDate) -> AppResult<Vec<OrderEvent>> {
        read_jsonl(&jsonl_day_path(dir, day))
    }

    /// 目录下已落盘的交易日（倒序），供流水页的日期选择使用。
    pub fn days(dir: &Path) -> AppResult<Vec<NaiveDate>> {
        jsonl_days(dir)
    }

    /// 导出某交易日的委托事件为 CSV（带 UTF-8 BOM），写到 `out_dir` 并返回路径。
    ///
    /// 同一委托的多行记录按观测时间排列，可直接还原「报单 → 部分成交 →
    /// 全部成交/撤单/拒单」的全过程。`tick_of` 语义同成交导出。
    pub fn export_day_csv(
        dir: &Path,
        day: NaiveDate,
        account: &str,
        out_dir: &Path,
        tick_of: impl Fn(&str) -> f64,
    ) -> AppResult<PathBuf> {
        let events = Self::read_day(dir, day)?;
        std::fs::create_dir_all(out_dir)?;
        let path = out_dir.join(format!("orders-{account}-{}.csv", day.format("%Y%m%d")));
        let mut text = String::from('\u{feff}');
        text.push_str(
            "观测时间,账户,合约,方向,开平,委托类型,委托价,触发价,数量,状态,已成交,成交均价,委托号,说明,组合\n",
        );
        for e in &events {
            let tick = tick_of(&e.instrument);
            let columns = [
                e.ts.format("%Y-%m-%d %H:%M:%S%.3f").to_string(),
                account.to_string(),
                e.instrument.clone(),
                e.direction.clone(),
                e.offset.clone(),
                e.order_type.clone(),
                e.price.map(|p| format_ticks(p, tick)).unwrap_or_default(),
                e.stop_price
                    .map(|p| format_ticks(p, tick))
                    .unwrap_or_default(),
                e.qty.to_string(),
                e.status.as_str().to_string(),
                e.filled_qty.to_string(),
                e.avg_fill_price
                    .map(|p| format_ticks(p, tick))
                    .unwrap_or_default(),
                e.order_ref.clone(),
                e.message.clone().unwrap_or_default(),
                e.combo.clone().unwrap_or_default(),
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

    /// 重启后从当天文件恢复签名集合，避免同一状态重复写。
    fn load_keys(dir: &Path, day: NaiveDate) -> AppResult<HashSet<String>> {
        let path = jsonl_day_path(dir, day);
        if !path.exists() {
            return Ok(HashSet::new());
        }
        let text = std::fs::read_to_string(&path)?;
        Ok(text
            .lines()
            .filter_map(|line| serde_json::from_str::<OrderEvent>(line).ok())
            .map(|e| format!("{}:{:?}:{}", e.order_id, e.status, e.filled_qty))
            .collect())
    }
}

/// 列出有交易归档的账户与交易日（成交明细 ∪ 委托事件）。
///
/// 成交写在账户根目录，委托事件写在 `journal/` 子目录，索引取两者并集；
/// 目录不存在时返回空列表（首次运行还没有 orders 目录，比报错更有用）。
pub fn journal_index(root: &Path) -> AppResult<Vec<JournalArchive>> {
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        if !entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            continue;
        }
        let account_dir = entry.path();
        let mut days = crate::journal::TradeJournal::days(&account_dir)?;
        days.extend(OrderJournal::days(&account_dir.join("journal"))?);
        days.sort_unstable_by(|a, b| b.cmp(a));
        days.dedup();
        if days.is_empty() {
            continue;
        }
        out.push(JournalArchive {
            name: entry.file_name().to_string_lossy().to_string(),
            days: days
                .iter()
                .map(|d| d.format("%Y-%m-%d").to_string())
                .collect(),
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;
    use yixin_core::{Direction, InstrumentId, Offset, OrderRequest, Price};

    fn order(status: OrderStatus, filled: i64) -> Order {
        let stamp = NaiveDate::from_ymd_opt(2026, 11, 20)
            .unwrap()
            .and_hms_opt(9, 0, 0)
            .unwrap();
        Order {
            id: 7,
            request: OrderRequest::limit(
                InstrumentId::new("SHFE", "rb2601"),
                Direction::Buy,
                Offset::Open,
                Price(3500),
                2,
            ),
            order_ref: "000007".into(),
            order_sys_id: None,
            status,
            filled_qty: filled,
            avg_fill_price: None,
            created_at: stamp,
            updated_at: stamp,
            message: None,
        }
    }

    #[test]
    fn writes_only_on_state_change() {
        let dir = tempfile::tempdir().unwrap();
        let mut j = OrderJournal::new(dir.path());
        let now = NaiveDate::from_ymd_opt(2026, 11, 20)
            .unwrap()
            .and_hms_opt(9, 0, 0)
            .unwrap();

        assert_eq!(
            j.record_changes(&[order(OrderStatus::Submitted, 0)], now)
                .unwrap(),
            1
        );
        // 同状态重复观测不重复写。
        assert_eq!(
            j.record_changes(&[order(OrderStatus::Submitted, 0)], now)
                .unwrap(),
            0
        );
        // 成交带来状态 + 数量变化，写一条。
        assert_eq!(
            j.record_changes(&[order(OrderStatus::Filled, 2)], now)
                .unwrap(),
            1
        );
        assert_eq!(j.written(), 2);

        // 重启后从文件恢复，不重复写。
        let mut again = OrderJournal::new(dir.path());
        assert_eq!(
            again
                .record_changes(&[order(OrderStatus::Filled, 2)], now)
                .unwrap(),
            0
        );
    }

    #[test]
    fn read_day_returns_events_and_index_is_desc() {
        let dir = tempfile::tempdir().unwrap();
        let mut j = OrderJournal::new(dir.path());
        let day = NaiveDate::from_ymd_opt(2026, 11, 18).unwrap();
        let now = day.and_hms_opt(9, 30, 0).unwrap();
        j.record_changes(&[order(OrderStatus::Submitted, 0)], now)
            .unwrap();
        j.record_changes(&[order(OrderStatus::Filled, 2)], now)
            .unwrap();

        // 读出顺序 = 落盘顺序（观测时间正序）。
        let events = OrderJournal::read_day(dir.path(), day).unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].status, OrderStatus::Submitted);
        assert_eq!(events[1].filled_qty, 2);

        // 索引只认 YYYYMMDD.jsonl，并按日期倒序。
        let older = day - chrono::Duration::days(1);
        j.record_changes(
            &[order(OrderStatus::Submitted, 0)],
            older.and_hms_opt(9, 0, 0).unwrap(),
        )
        .unwrap();
        assert_eq!(OrderJournal::days(dir.path()).unwrap(), vec![day, older]);
    }

    #[test]
    fn missing_day_reads_empty() {
        let dir = tempfile::tempdir().unwrap();
        let day = NaiveDate::from_ymd_opt(2026, 11, 18).unwrap();
        assert!(OrderJournal::read_day(dir.path(), day).unwrap().is_empty());
        assert!(OrderJournal::days(dir.path()).unwrap().is_empty());
    }

    #[test]
    fn event_carries_key_fields() {
        let dir = tempfile::tempdir().unwrap();
        let mut j = OrderJournal::new(dir.path());
        let now = NaiveDate::from_ymd_opt(2026, 11, 20)
            .unwrap()
            .and_hms_opt(9, 30, 0)
            .unwrap();
        j.record_changes(&[order(OrderStatus::Accepted, 0)], now)
            .unwrap();
        let path = dir.path().join("20261120.jsonl");
        let text = std::fs::read_to_string(path).unwrap();
        let ev: OrderEvent = serde_json::from_str(text.lines().next().unwrap()).unwrap();
        assert_eq!(ev.order_id, 7);
        assert_eq!(ev.instrument, "SHFE.rb2601");
        assert_eq!(ev.qty, 2);
        assert_eq!(ev.status, OrderStatus::Accepted);
    }
}
