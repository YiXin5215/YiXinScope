//! 模拟撮合网关与市价单保护。
//!
//! 从 [`crate::live`] 中抽出的独立职责：只负责「内存挂单 → 行情驱动撮合」，
//! 不持有引擎状态。撮合规则与回测共用 [`crate::matcher`]，因此模拟盘跑通
//! 意味着回测的成交假设是可实现的。

use std::sync::{Mutex, MutexGuard};

use chrono::{NaiveDate, NaiveDateTime};
use yixin_core::{
    Bar, Direction, Event, OrderId, OrderRequest, OrderRouter, OrderStatus, OrderType, OrderUpdate,
    Price, RouterError, SpecSource,
};

use crate::matcher::{self, MatchOutcome, PendingOrder};

/// 模拟撮合网关：实现 [`OrderRouter`]，把挂单留在内存里，由行情驱动成交。
pub struct SimRouter {
    inner: Mutex<SimInner>,
    slippage_ticks: i64,
}

struct SimInner {
    now: NaiveDateTime,
    next_id: OrderId,
    pending: Vec<PendingOrder>,
    events: Vec<Event>,
}

impl SimRouter {
    pub fn new(slippage_ticks: i64) -> Self {
        let epoch = NaiveDate::from_ymd_opt(1970, 1, 1)
            .unwrap()
            .and_hms_opt(0, 0, 0)
            .unwrap();
        SimRouter {
            inner: Mutex::new(SimInner {
                now: epoch,
                next_id: 1,
                pending: Vec::new(),
                events: Vec::new(),
            }),
            slippage_ticks,
        }
    }

    /// 防中毒锁：回报线程与引擎线程共享撮合器，一次 panic 不应让锁永久报废。
    fn lock(&self) -> MutexGuard<'_, SimInner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn pending_count(&self) -> usize {
        self.lock().pending.len()
    }

    /// 用一根 bar 撮合挂单，返回需要引擎处理的事件。
    pub fn on_bar(&self, bar: &Bar, specs: &dyn SpecSource) -> Vec<Event> {
        let mut g = self.lock();
        g.now = bar.dt;
        let pending = std::mem::take(&mut g.pending);
        let mut keep = Vec::with_capacity(pending.len());
        for order in pending {
            if order.request.instrument != bar.instrument {
                keep.push(order);
                continue;
            }
            let Some(spec) = specs.spec(&bar.instrument) else {
                g.events.push(Event::OrderUpdate(OrderUpdate {
                    order_id: order.id,
                    status: OrderStatus::Rejected,
                    filled_qty: 0,
                    last_price: None,
                    message: Some(format!("缺少合约规格 {}", bar.instrument)),
                    ts: bar.dt,
                    cancel_rejected: false,
                }));
                continue;
            };
            match matcher::try_match(&order, bar, &spec, self.slippage_ticks) {
                MatchOutcome::Filled { price, qty } => {
                    let status = if qty >= order.request.qty {
                        OrderStatus::Filled
                    } else {
                        OrderStatus::PartiallyFilled
                    };
                    g.events.push(Event::OrderUpdate(OrderUpdate {
                        order_id: order.id,
                        status,
                        filled_qty: qty,
                        last_price: Some(price),
                        message: None,
                        ts: bar.dt,
                        cancel_rejected: false,
                    }));
                    if qty < order.request.qty {
                        if order.request.order_type == OrderType::FAK {
                            // FAK 未成交部分当场撤销，不留到下一根 bar。
                            g.events.push(Event::OrderUpdate(OrderUpdate {
                                order_id: order.id,
                                status: OrderStatus::Canceled,
                                filled_qty: qty,
                                last_price: None,
                                message: Some("FAK 未成交部分已撤".into()),
                                ts: bar.dt,
                                cancel_rejected: false,
                            }));
                        } else {
                            keep.push(order);
                        }
                    }
                }
                MatchOutcome::Pending | MatchOutcome::Blocked => keep.push(order),
                MatchOutcome::Killed(msg) => {
                    g.events.push(Event::OrderUpdate(OrderUpdate {
                        order_id: order.id,
                        status: OrderStatus::Canceled,
                        filled_qty: 0,
                        last_price: None,
                        message: Some(msg),
                        ts: bar.dt,
                        cancel_rejected: false,
                    }));
                }
                MatchOutcome::Rejected(msg) => {
                    g.events.push(Event::OrderUpdate(OrderUpdate {
                        order_id: order.id,
                        status: OrderStatus::Rejected,
                        filled_qty: 0,
                        last_price: None,
                        message: Some(msg),
                        ts: bar.dt,
                        cancel_rejected: false,
                    }));
                }
            }
        }
        g.pending = keep;
        std::mem::take(&mut g.events)
    }
}

impl OrderRouter for SimRouter {
    fn place_order(&self, req: OrderRequest) -> std::result::Result<OrderId, RouterError> {
        let mut g = self.lock();
        let id = g.next_id;
        g.next_id += 1;
        let now = g.now;
        let trading_day = now.date();
        g.pending.push(PendingOrder {
            id,
            request: req,
            created_at: now,
            created_trading_day: trading_day,
            trail_extreme: None,
            skip_bars: 0,
            extra_slip_ticks: 0,
        });
        Ok(id)
    }

    fn cancel_order(&self, id: OrderId) -> std::result::Result<(), RouterError> {
        let mut g = self.lock();
        let before = g.pending.len();
        g.pending.retain(|o| o.id != id);
        if g.pending.len() == before {
            return Err(RouterError::Rejected(format!("订单 #{id} 不存在或已成交")));
        }
        Ok(())
    }
}

/// 市价单价格保护：把 AnyPrice 换成「最新价 ± N tick」的可成交限价。
///
/// 买单向上让 N 档、卖单向下让 N 档，保证正常波动内能成交；超出就让订单挂着，
/// 由后续订单/撤单处理——比"买到板价"划算得多。`protect_ticks <= 0` 时不改单。
pub(crate) fn protect_market_order(req: &mut OrderRequest, last: Price, protect_ticks: i64) {
    if req.order_type != OrderType::Market || protect_ticks <= 0 {
        return;
    }
    let px = match req.direction {
        Direction::Buy => last.ticks().saturating_add(protect_ticks),
        Direction::Sell => last.ticks().saturating_sub(protect_ticks),
    };
    req.price = Some(Price::from_ticks(px.max(1)));
    req.order_type = OrderType::Limit;
}
