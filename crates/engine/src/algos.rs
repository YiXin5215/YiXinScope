//! 本地算法单：TWAP / POV 父单与子单视图。
//!
//! 与条件单同一哲学：父单只存在于本地，子单仍走 [`crate::LiveEngine::submit`]，
//! 自动获得事前风控、频控与保证金预检；子单被拒时父单挂起等人工恢复，
//! 不自动重试（避免风控拒绝被无限重放）。
//!
//! 持久化复用条件单的「临时文件 + rename」模式，跨交易日整批失效。

use std::collections::HashMap;

use chrono::{Duration, NaiveDate, NaiveDateTime};
use serde::{Deserialize, Serialize};
use ts_rs::TS;
use yixin_core::{Direction, InstrumentId, Offset, OrderId, Side};

/// 算法类型与参数。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AlgoKind {
    /// 每 `interval_secs` 切一刀，共 `slices` 刀，尾刀吞余量。
    Twap { slices: usize, interval_secs: u64 },
    /// 按盘口深度参与率下单：子单手数 = min(剩余, max(1, 对手档量 × pct))。
    Pov { participation_pct: f64 },
}

impl AlgoKind {
    /// 展示用名称。
    pub fn label(&self) -> &'static str {
        match self {
            AlgoKind::Twap { .. } => "TWAP",
            AlgoKind::Pov { .. } => "POV",
        }
    }

    /// 参数合法性校验。
    pub fn validate(&self) -> Result<(), String> {
        match self {
            AlgoKind::Twap {
                slices,
                interval_secs,
            } => {
                if *slices == 0 {
                    return Err("TWAP 切刀数必须大于 0".into());
                }
                if *interval_secs == 0 {
                    return Err("TWAP 切刀间隔必须大于 0 秒".into());
                }
                if *slices > 10_000 {
                    return Err("TWAP 切刀数过大（上限 10000）".into());
                }
                Ok(())
            }
            AlgoKind::Pov { participation_pct } => {
                if !(*participation_pct > 0.0 && *participation_pct <= 1.0) {
                    return Err("POV 参与率需在 (0, 1] 之间".into());
                }
                Ok(())
            }
        }
    }
}

/// 创建算法单的请求。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct AlgoRequest {
    #[ts(type = "string")]
    pub instrument: InstrumentId,
    pub side: Side,
    pub offset: Offset,
    pub total_qty: i64,
    pub kind: AlgoKind,
}

impl AlgoRequest {
    /// 父单方向对应的下单方向。
    pub fn direction(&self) -> Direction {
        match self.side {
            Side::Long => Direction::Buy,
            Side::Short => Direction::Sell,
        }
    }
}

/// 算法单状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AlgoStatus {
    /// 切片中。
    Active,
    /// 子单被拒，等待人工恢复。
    Halted,
    /// 全部成交。
    Completed,
    /// 人工撤销 / 跨日失效 / 引擎停止。
    Canceled,
}

/// 算法单视图（快照/接口返回）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct AlgoView {
    pub id: u64,
    pub instrument: String,
    pub side: Side,
    pub offset: Offset,
    pub total_qty: i64,
    /// 子单累计成交。
    pub filled_qty: i64,
    /// 已成交均价（元）；尚无成交时为空。
    pub avg_fill_price: Option<f64>,
    pub kind: AlgoKind,
    pub status: AlgoStatus,
    /// 终止原因（`completed` / `canceled` / `halted:xxx`）。
    pub done_reason: Option<String>,
    /// 下一刀计划时刻（TWAP）；POV 为空。
    pub next_slice_at: Option<NaiveDateTime>,
    /// 已发出的子单数。
    pub children: usize,
}

/// 引擎内部的算法单状态。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActiveAlgo {
    pub id: u64,
    pub instrument: InstrumentId,
    pub side: Side,
    pub offset: Offset,
    pub total_qty: i64,
    pub filled_qty: i64,
    /// 累计成交金额（元），用于均价展示。
    pub filled_value: f64,
    pub kind: AlgoKind,
    pub next_slice_at: NaiveDateTime,
    /// TWAP 已发出的刀数。
    pub slices_sent: usize,
    pub children: Vec<OrderId>,
    pub done_reason: Option<String>,
}

impl ActiveAlgo {
    /// 是否仍在切片（含挂起：挂起保留剩余量，等人工恢复）。
    pub fn is_live(&self) -> bool {
        match self.done_reason.as_deref() {
            None => true,
            Some(reason) => reason.starts_with("halted"),
        }
    }

    pub fn status(&self) -> AlgoStatus {
        match self.done_reason.as_deref() {
            None => AlgoStatus::Active,
            Some(r) if r.starts_with("halted") => AlgoStatus::Halted,
            Some("completed") => AlgoStatus::Completed,
            Some(_) => AlgoStatus::Canceled,
        }
    }

    pub fn direction(&self) -> Direction {
        match self.side {
            Side::Long => Direction::Buy,
            Side::Short => Direction::Sell,
        }
    }

    /// 转为界面视图；成交均价按「元/手」口径（`filled_value` 为价格×手数）。
    pub fn view(&self) -> AlgoView {
        AlgoView {
            id: self.id,
            instrument: self.instrument.to_string(),
            side: self.side,
            offset: self.offset,
            total_qty: self.total_qty,
            filled_qty: self.filled_qty,
            avg_fill_price: (self.filled_qty > 0)
                .then_some(self.filled_value / (self.filled_qty as f64)),
            kind: self.kind.clone(),
            status: self.status(),
            done_reason: self.done_reason.clone(),
            next_slice_at: match self.kind {
                AlgoKind::Twap { .. } => Some(self.next_slice_at),
                AlgoKind::Pov { .. } => None,
            },
            children: self.children.len(),
        }
    }
}

/// 算法单快照（持久化 `algos.json`）。
#[derive(Debug, Serialize, Deserialize)]
pub struct AlgoSnapshot {
    pub version: u32,
    /// 快照所属交易日；缺失时整份快照忽略（无法判断是否已跨日）。
    pub trading_day: Option<NaiveDate>,
    pub next_id: u64,
    pub items: Vec<ActiveAlgo>,
}

/// 引擎侧的算法单集合（纯数据，不含 IO）。
#[derive(Debug, Default)]
pub struct AlgoBook {
    pub algos: Vec<ActiveAlgo>,
    pub next_id: u64,
}

impl AlgoBook {
    /// 子单在途数量（已发未成交），按父单 ID 汇总。
    pub fn inflight(&self, orders: &HashMap<OrderId, yixin_core::Order>) -> HashMap<u64, i64> {
        let mut out: HashMap<u64, i64> = HashMap::new();
        for algo in &self.algos {
            let mut qty = 0;
            for child in &algo.children {
                if let Some(order) = orders.get(child) {
                    if order.status.is_active() {
                        qty += (order.request.qty - order.filled_qty).max(0);
                    }
                }
            }
            out.insert(algo.id, qty);
        }
        out
    }

    pub fn find(&self, id: u64) -> Option<&ActiveAlgo> {
        self.algos.iter().find(|a| a.id == id)
    }

    pub fn find_mut(&mut self, id: u64) -> Option<&mut ActiveAlgo> {
        self.algos.iter_mut().find(|a| a.id == id)
    }
}

/// TWAP 单刀数量：均分后由尾刀吞余量。
///
/// `slices_left` 含当前这一刀；返回 `None` 表示剩余量已被在途子单覆盖。
pub fn twap_slice_qty(
    total: i64,
    filled: i64,
    inflight: i64,
    slices: usize,
    slices_left: usize,
) -> Option<i64> {
    let remaining = total - filled;
    if remaining <= 0 {
        return None;
    }
    let free = remaining - inflight;
    if free <= 0 {
        return None;
    }
    let target = if slices_left <= 1 {
        remaining
    } else {
        (total / slices.max(1) as i64).max(1)
    };
    Some(target.min(free).max(0)).filter(|q| *q > 0)
}

/// POV 子单数量：对手档位量 × 参与率，至少 1 手。
pub fn pov_slice_qty(remaining: i64, opponent_volume: i64, participation_pct: f64) -> Option<i64> {
    if remaining <= 0 || opponent_volume <= 0 {
        return None;
    }
    let qty = ((opponent_volume as f64) * participation_pct).floor() as i64;
    Some(qty.max(1).min(remaining))
}

/// TWAP 下一刀时刻：至少向前推一个间隔，避免补跑时连续砸盘。
pub fn next_twap_at(now: NaiveDateTime, interval_secs: u64) -> NaiveDateTime {
    now + Duration::seconds(interval_secs.min(i64::MAX as u64) as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn twap_slices_balance_with_last_absorbing_remainder() {
        // 5 手切 5 刀：前 4 刀各 1 手，尾刀吞余量。
        assert_eq!(twap_slice_qty(5, 0, 0, 5, 5), Some(1));
        assert_eq!(twap_slice_qty(5, 4, 0, 5, 1), Some(1));
        // 10 手切 3 刀：每刀 3 手，尾刀 4 手。
        assert_eq!(twap_slice_qty(10, 0, 0, 3, 3), Some(3));
        assert_eq!(twap_slice_qty(10, 9, 0, 3, 1), Some(1));
        assert_eq!(twap_slice_qty(10, 6, 0, 3, 1), Some(4));
        // 在途已覆盖剩余量：不再发新刀。
        assert_eq!(twap_slice_qty(10, 0, 10, 5, 5), None);
    }

    #[test]
    fn pov_caps_by_depth() {
        // 对手 10 手 × 20% = 2 手。
        assert_eq!(pov_slice_qty(100, 10, 0.2), Some(2));
        // 深度很小也至少 1 手，但不超过剩余量。
        assert_eq!(pov_slice_qty(100, 1, 0.01), Some(1));
        assert_eq!(pov_slice_qty(1, 100, 0.5), Some(1));
        // 无深度或已无剩余：不发单。
        assert_eq!(pov_slice_qty(100, 0, 0.2), None);
        assert_eq!(pov_slice_qty(0, 10, 0.2), None);
    }

    #[test]
    fn kind_validation() {
        assert!(
            AlgoKind::Twap {
                slices: 3,
                interval_secs: 60
            }
            .validate()
            .is_ok()
        );
        assert!(
            AlgoKind::Twap {
                slices: 0,
                interval_secs: 60
            }
            .validate()
            .is_err()
        );
        assert!(
            AlgoKind::Pov {
                participation_pct: 0.1
            }
            .validate()
            .is_ok()
        );
        assert!(
            AlgoKind::Pov {
                participation_pct: 0.0
            }
            .validate()
            .is_err()
        );
        assert!(
            AlgoKind::Pov {
                participation_pct: 1.5
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn view_reports_progress_and_status() {
        let algo = ActiveAlgo {
            id: 7,
            instrument: "SHFE.rb2601".parse().unwrap(),
            side: Side::Long,
            offset: Offset::Open,
            total_qty: 10,
            filled_qty: 4,
            filled_value: 4.0 * 3000.0,
            kind: AlgoKind::Twap {
                slices: 5,
                interval_secs: 60,
            },
            next_slice_at: chrono::NaiveDate::from_ymd_opt(2026, 11, 13)
                .unwrap()
                .and_hms_opt(9, 5, 0)
                .unwrap(),
            slices_sent: 2,
            children: vec![1, 2],
            done_reason: Some("halted:超出单笔上限".into()),
        };
        let v = algo.view();
        assert_eq!(v.status, AlgoStatus::Halted);
        assert_eq!(v.filled_qty, 4);
        assert!((v.avg_fill_price.unwrap() - 3000.0).abs() < 1e-9);
        assert_eq!(v.children, 2);
    }

    #[test]
    fn coefficient_maps_side_to_direction() {
        let req = AlgoRequest {
            instrument: "SHFE.rb2601".parse().unwrap(),
            side: Side::Short,
            offset: Offset::Close,
            total_qty: 3,
            kind: AlgoKind::Pov {
                participation_pct: 0.2,
            },
        };
        assert_eq!(req.direction(), Direction::Sell);
    }
}
