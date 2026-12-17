//! `BacktestEngine` 的sync_strategy_orders、apply_strategy_cancels、reject_order职责。

use super::*;

impl BacktestEngine {
    /// 把挂单队列同步给策略（与实盘同一语义：能区分被拒与在途）。
    pub(super) fn sync_strategy_orders(&self) {
        let views = self
            .pending
            .iter()
            .map(|p| OrderView {
                id: p.id,
                instrument: p.request.instrument.clone(),
                direction: p.request.direction,
                offset: p.request.offset,
                price: p.request.price,
                qty: p.request.qty,
                filled_qty: self.orders.get(&p.id).map(|o| o.filled_qty).unwrap_or(0),
                status: OrderStatus::Accepted,
            })
            .collect();
        self.ctx.set_active_orders(views);
    }

    /// 执行策略提出的撤单请求：把订单从挂单队列摘掉并标记为已撤。
    pub(super) fn apply_strategy_cancels(&mut self, ts: NaiveDateTime) {
        let ids = self.ctx.drain_cancels();
        for id in ids {
            let before = self.pending.len();
            self.pending.retain(|p| p.id != id);
            if self.pending.len() == before {
                // 已经成交或不存在的委托，撤单无意义。
                continue;
            }
            self.update_order_status(
                id,
                OrderStatus::Canceled,
                0,
                None,
                Some("策略撤单".into()),
                ts,
            );
        }
    }

    pub(super) fn reject_order(&mut self, id: OrderId, ts: NaiveDateTime, reason: &str) {
        self.update_order_status(
            id,
            OrderStatus::Rejected,
            0,
            None,
            Some(reason.to_string()),
            ts,
        );
        self.log("WARN", ts, format!("订单 #{id} 被拒: {reason}"));
        let instrument = self
            .orders
            .get(&id)
            .map(|o| o.request.instrument.to_string())
            .unwrap_or_default();
        self.risk_rejects.push(RiskRejectRecord {
            ts,
            instrument,
            reason: reason.to_string(),
        });
    }

    pub(super) fn update_order_status(
        &mut self,
        id: OrderId,
        status: OrderStatus,
        filled_qty: i64,
        price: Option<Price>,
        message: Option<String>,
        ts: NaiveDateTime,
    ) {
        if let Some(o) = self.orders.get_mut(&id) {
            o.status = status;
            o.filled_qty = filled_qty.max(o.filled_qty);
            if price.is_some() {
                o.avg_fill_price = price;
            }
            o.updated_at = ts;
            o.message = message;
        }
    }

    /// 校验并挂单：本地资金/持仓校验 + 事前风控。
    pub(super) fn enqueue(&mut self, req: OrderRequest, ts: NaiveDateTime, day: NaiveDate) {
        let Some(spec) = self.specs.spec(&req.instrument) else {
            self.log("ERROR", ts, format!("缺少合约规格 {}", req.instrument));
            return;
        };
        if req.qty <= 0 {
            self.log("WARN", ts, "拒单：手数必须大于 0");
            return;
        }

        let last = self.last_prices.get(&req.instrument).copied();
        if req.offset.is_close() {
            let side = if req.direction == Direction::Sell {
                Side::Long
            } else {
                Side::Short
            };
            let have = self
                .book
                .position(&req.instrument, side)
                .map(|p| p.qty())
                .unwrap_or(0);
            if have < req.qty {
                let msg = format!("平仓 {} 手但持仓仅 {} 手", req.qty, have);
                self.log("WARN", ts, msg.clone());
                self.risk_rejects.push(RiskRejectRecord {
                    ts,
                    instrument: req.instrument.to_string(),
                    reason: msg,
                });
                return;
            }
        } else {
            let price = req.price.or(last).unwrap_or(Price::ZERO);
            let underlying_price = spec.option.as_ref().and_then(|o| {
                let uspec = self.specs.spec(&o.underlying)?;
                self.last_prices
                    .get(&o.underlying)
                    .map(|p| p.to_f64(uspec.tick_size))
            });
            let need = spec.open_cost(price, req.qty, req.direction, underlying_price)
                + spec.commission(price, req.qty, req.offset, false);
            if need > self.book.account().available {
                let msg = format!(
                    "资金不足：需要 {:.2}，可用 {:.2}",
                    need.yuan(),
                    self.book.account().available.yuan()
                );
                self.log("WARN", ts, msg.clone());
                self.risk_rejects.push(RiskRejectRecord {
                    ts,
                    instrument: req.instrument.to_string(),
                    reason: msg,
                });
                return;
            }
        }

        // 先算出风控结论再统一记日志：`risk` 借用 self.risk 期间不能再调用 &mut self 方法。
        let mut rejection: Option<String> = None;
        if let Some(risk) = self.risk.as_mut() {
            let rctx = RiskContext {
                spec: Some(&spec),
                last_price: last,
                net_position: self.book.net_qty(&req.instrument),
                available: self.book.account().available,
                day_pnl: self.book.day_pnl(),
                now: ts,
            };
            if let Err(rej) = risk.check(&req, &rctx) {
                rejection = Some(rej.to_string());
            }
        }
        if let Some(reason) = rejection {
            self.log("WARN", ts, format!("风控拒绝: {reason}"));
            self.risk_rejects.push(RiskRejectRecord {
                ts,
                instrument: req.instrument.to_string(),
                reason,
            });
            return;
        }

        let id = self.next_order_id;
        self.next_order_id += 1;
        let order = Order {
            id,
            request: req.clone(),
            order_ref: format!("{id:06}"),
            order_sys_id: None,
            status: OrderStatus::Pending,
            filled_qty: 0,
            avg_fill_price: None,
            created_at: ts,
            updated_at: ts,
            message: None,
        };
        self.orders.insert(id, order);
        self.pending.push(PendingOrder {
            id,
            request: req,
            created_at: ts,
            created_trading_day: day,
            trail_extreme: None,
            skip_bars: 0,
            extra_slip_ticks: 0,
        });
    }
}
