//! `LiveEngine` 的place、modify、cancel_expired等职责簇。

use super::*;

impl LiveEngine {
    /// 手动下单（UI 按钮、风控演练）：与策略单一视同仁地过风控。
    pub fn place(&mut self, req: OrderRequest) -> Result<Option<OrderId>> {
        let ts = self.now();
        self.submit(0, req, ts)
    }

    /// 改价：活动限价单撤单重发；本地条件单直接更新触发价。
    ///
    /// 返回新单号（条件单改触发价返回原单号）。市价/即时单不允许改价。
    pub fn modify(&mut self, id: OrderId, price: Price) -> Result<Option<OrderId>> {
        let Some(order) = self.orders.get(&id).cloned() else {
            return Err(EngineError::Router(format!("订单 #{id} 不存在")));
        };
        if !order.status.is_active() {
            return Err(EngineError::Router(format!("订单 #{id} 已结束，不能改价")));
        }
        // 本地条件单：只改触发价，不发往柜台。
        if self.conditional.contains_key(&id) {
            let now = self.now();
            if let Some(local) = self.conditional.get_mut(&id) {
                local.request.stop_price = Some(price);
            }
            if let Some(o) = self.orders.get_mut(&id) {
                o.request.stop_price = Some(price);
                o.updated_at = now;
                o.message = Some(format!("条件单待触发 @{}", price.ticks()));
            }
            self.save_conditionals();
            return Ok(Some(id));
        }
        if matches!(order.request.order_type, OrderType::Market) {
            return Err(EngineError::Router("市价单不支持改价，请撤单重下".into()));
        }
        self.cancel(id)?;
        let mut req = order.request;
        req.price = Some(price);
        self.place(req)
    }

    /// GTD 到期检查：所有活动单到期（含到期时刻）未成交即撤单。
    ///
    /// 网关单走正常撤单流程（本地 + 柜台）；本地条件单已在
    /// `check_conditional` 中先行终结，不会重复处理。
    pub(super) fn cancel_expired(&mut self, ts: NaiveDateTime) {
        let due: Vec<OrderId> = self
            .orders
            .values()
            .filter(|o| o.status.is_active() && o.request.valid_until.is_some_and(|v| v <= ts))
            .map(|o| o.id)
            .collect();
        for id in due {
            if let Err(e) = self.cancel(id) {
                tracing::warn!(order_id = id, error = %e, "GTD 到期撤单失败");
            }
        }
    }

    /// 撤单：先更新本地状态，再通知网关。
    pub fn cancel(&mut self, id: OrderId) -> Result<()> {
        let now = self.now();
        if let Some(risk) = self.risk.as_mut() {
            let instrument = self
                .orders
                .get(&id)
                .map(|o| o.request.instrument.to_string())
                .unwrap_or_default();
            if let Err(rej) = risk.check_cancel(now, &instrument, id) {
                return Err(EngineError::RiskRejected(rej.to_string()));
            }
        }
        // 本地条件单尚未发往柜台，直接摘掉即可。
        if self.conditional.remove(&id).is_some() {
            if let Some(order) = self.orders.get_mut(&id) {
                order.status = OrderStatus::Canceled;
                order.updated_at = now;
                order.message = Some("条件单已手工撤销".into());
            }
            self.save_conditionals();
            return Ok(());
        }
        self.router
            .cancel_order(id)
            .map_err(|e| EngineError::Router(e.to_string()))?;
        if let Some(order) = self.orders.get_mut(&id) {
            order.status = OrderStatus::Canceled;
            order.updated_at = now;
            order.message = Some("手动撤单".into());
        }
        Ok(())
    }

    /// 行情断流时暂停开仓：tick 停止到达，本地最新价与止损判断已不可信。
    /// 与柜台断线、人工急停相互独立，各自可单独解除。
    pub fn set_market_data_halt(&mut self, reason: Option<String>) {
        let Some(risk) = self.risk.as_mut() else {
            return;
        };
        match reason {
            Some(reason) => risk.halt_with(yixin_scope_risk::HaltSource::MarketData, reason),
            None => {
                risk.resume(yixin_scope_risk::HaltSource::MarketData);
            }
        }
    }

    /// 人工急停：不结束会话，只停止开仓并撤掉全部活动委托。
    ///
    /// 返回 `(成功撤单数, 失败撤单数)`。失败通常意味着委托已在交易所成交或
    /// 已进入终态，调用方需提示人工核对而非重试。
    pub fn emergency_stop(&mut self, reason: impl Into<String>) -> (usize, usize) {
        let reason = reason.into();
        if let Some(risk) = self.risk.as_mut() {
            risk.halt_with(yixin_scope_risk::HaltSource::Manual, reason.clone());
        }
        // 急停后算法单不得自动补砸：统一挂起，等人工恢复。
        self.halt_all_algos("人工急停");
        self.cancel_active_orders(&format!("人工急停：{reason}"))
    }

    /// 解除人工急停。日亏损/保证金/断线/行情断流造成的熔断由各自监控路径
    /// 下一轮重新判定，不会因为解除急停而被一并放行。
    pub fn resume_manual_halt(&mut self) -> bool {
        self.risk
            .as_mut()
            .is_some_and(|r| r.resume(yixin_scope_risk::HaltSource::Manual))
    }

    /// 撤掉所有活动委托；本地状态只在网关确认撤销后置为 Canceled。
    pub(super) fn cancel_active_orders(&mut self, message: &str) -> (usize, usize) {
        let now = self.now();
        let mut ok = 0;
        // 本地条件单不经过柜台，先直接终结。
        let local: Vec<OrderId> = self.conditional.keys().copied().collect();
        let had_local = !local.is_empty();
        for id in local {
            self.conditional.remove(&id);
            if let Some(order) = self.orders.get_mut(&id) {
                order.status = OrderStatus::Canceled;
                order.updated_at = now;
                order.message = Some(message.to_string());
            }
            ok += 1;
        }
        if had_local {
            self.save_conditionals();
        }
        let active: Vec<OrderId> = self
            .orders
            .values()
            .filter(|o| o.status.is_active())
            .map(|o| o.id)
            .collect();
        let mut failed = 0;
        for id in active {
            match self.router.cancel_order(id) {
                Ok(()) => {
                    ok += 1;
                    if let Some(order) = self.orders.get_mut(&id) {
                        order.status = OrderStatus::Canceled;
                        order.updated_at = now;
                        order.message = Some(message.to_string());
                    }
                }
                Err(e) => {
                    failed += 1;
                    tracing::warn!(order_id = id, error = %e, "撤单失败");
                }
            }
        }
        (ok, failed)
    }

    /// 批量撤单：按范围撤掉活动委托，**不联动停止开仓**。
    ///
    /// 与 [`Self::emergency_stop`] 的区别：急停属于「暂停交易」能力（全撤 + 停止开仓），
    /// 这里只验证报告里的「批量撤单」项。逐笔仍走 [`Self::cancel`]，因此每秒/每日
    /// 撤单频控一样生效；撞上频控立即中止并返回 `halted_by`，由界面提示分批，
    /// 不在命令线程里 sleep 重试。
    pub fn cancel_batch(&mut self, scope: CancelScope) -> BatchCancelReport {
        let mut report = BatchCancelReport::default();
        let targets: Vec<OrderId> = match scope {
            CancelScope::All => self.active_order_ids(),
            CancelScope::Instrument(id) => self
                .orders
                .values()
                .filter(|o| o.status.is_active() && o.request.instrument == id)
                .map(|o| o.id)
                .collect(),
            CancelScope::Selected(ids) => {
                let mut picked = Vec::new();
                for id in ids {
                    if self.orders.get(&id).is_some_and(|o| o.status.is_active()) {
                        picked.push(id);
                    } else {
                        report.skipped += 1;
                    }
                }
                picked
            }
        };
        let total = targets.len();
        for (index, id) in targets.iter().enumerate() {
            match self.cancel(*id) {
                Ok(()) => report.submitted += 1,
                // 频控/日上限：中止而不是继续撞，剩下的笔数计入 throttled。
                Err(EngineError::RiskRejected(reason)) => {
                    report.throttled = total - index;
                    report.halted_by = Some(reason);
                    break;
                }
                Err(e) => {
                    report.failed += 1;
                    tracing::warn!(order_id = id, error = %e, "批量撤单失败");
                }
            }
        }
        report
    }

    /// 当前所有活动委托号（含本地条件单）。
    pub(super) fn active_order_ids(&self) -> Vec<OrderId> {
        self.orders
            .values()
            .filter(|o| o.status.is_active())
            .map(|o| o.id)
            .collect()
    }

    /// 事前风控 + 本地资金校验，通过后交给网关；`slot_id` 记录订单归属实例。
    pub(super) fn submit(
        &mut self,
        slot_id: u64,
        mut req: OrderRequest,
        ts: NaiveDateTime,
    ) -> Result<Option<OrderId>> {
        let Some(spec) = self.specs.spec(&req.instrument) else {
            self.last_reject = Some(format!("缺少合约规格 {}", req.instrument));
            tracing::error!(instrument = %req.instrument, "缺少合约规格，拒绝下单");
            return Ok(None);
        };
        if req.qty <= 0 {
            self.last_reject = Some("手数必须大于 0".into());
            tracing::warn!(qty = req.qty, "拒单：手数必须大于 0");
            return Ok(None);
        }
        if req.order_type.needs_limit_price() && req.price.is_none() {
            self.last_reject = Some("限价/止损限价单缺少价格".into());
            tracing::warn!(instrument = %req.instrument, "拒单：限价单缺少价格");
            return Ok(None);
        }
        if req.order_type.is_conditional() && req.stop_price.is_none() {
            self.last_reject = Some("条件单缺少触发价".into());
            tracing::warn!(instrument = %req.instrument, "拒单：条件单缺少触发价");
            return Ok(None);
        }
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
                self.last_reject = Some(format!("平仓手数 {} 超过持仓 {} 手", req.qty, have));
                tracing::warn!(
                    instrument = %req.instrument,
                    need = req.qty,
                    have,
                    "拒单：平仓手数超过持仓"
                );
                return Ok(None);
            }
        }

        let last = self.last_prices.get(&req.instrument).copied();
        // 市价单价格保护：只知道最新价时，把 AnyPrice 换成「最新价 ± N tick」
        // 的可成交限价，最多吃 N 档就放弃，避免不活跃合约被扫到板价。
        if let Some(last) = last {
            protect_market_order(&mut req, last, self.config.market_protect_ticks);
        }
        let mut rejection: Option<String> = None;
        if let Some(risk) = self.risk.as_mut() {
            let rctx = RiskContext {
                spec: Some(&spec),
                // 条件单尚未触发时用触发价估算资金占用，比最新价更保守。
                last_price: req.stop_price.or(last),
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
            self.last_reject = Some(reason.clone());
            if let Some(counters) = &self.config.counters {
                counters.inc_risk_rejects();
            }
            tracing::warn!(instrument = %req.instrument, %reason, "风控拒绝");
            return Ok(None);
        }

        // CTP 模式：条件单先留在本地，tick 触发后再转成市价/限价发往柜台。
        if req.order_type.is_conditional() && self.sim.is_none() {
            self.next_conditional_id += 1;
            let mut id = LOCAL_CONDITIONAL_ID_BASE + self.next_conditional_id;
            while self.orders.contains_key(&id) {
                self.next_conditional_id += 1;
                id = LOCAL_CONDITIONAL_ID_BASE + self.next_conditional_id;
            }
            let stop = req.stop_price.map(|p| p.ticks()).unwrap_or(0);
            let order = Order {
                id,
                request: req,
                order_ref: format!("C{id:06}"),
                order_sys_id: None,
                status: OrderStatus::Submitted,
                filled_qty: 0,
                avg_fill_price: None,
                created_at: ts,
                updated_at: ts,
                message: Some(format!("条件单待触发 @{stop}")),
            };
            self.orders.insert(id, order.clone());
            self.conditional.insert(id, order);
            self.order_slot.insert(id, slot_id);
            self.last_reject = None;
            self.save_conditionals();
            return Ok(Some(id));
        }

        let id = match self.router.place_order(req.clone()) {
            Ok(id) => id,
            Err(e) => {
                self.last_reject = Some(format!("网关下单失败：{e}"));
                tracing::error!(instrument = %req.instrument, error = %e, "网关下单失败");
                return Ok(None);
            }
        };
        self.last_reject = None;

        let order = Order {
            id,
            request: req,
            order_ref: format!("{id:06}"),
            order_sys_id: None,
            status: OrderStatus::Submitted,
            filled_qty: 0,
            avg_fill_price: None,
            created_at: ts,
            updated_at: ts,
            message: None,
        };
        self.orders.insert(id, order);
        self.order_slot.insert(id, slot_id);
        Ok(Some(id))
    }

    /// 成交入账：账户簿是唯一权威，策略只收到通知。
    pub(super) fn apply_fill(
        &mut self,
        order: &Order,
        price: Price,
        qty: i64,
        ts: NaiveDateTime,
    ) -> Result<()> {
        let Some(spec) = self.specs.spec(&order.request.instrument) else {
            return Err(EngineError::MissingSpec(
                order.request.instrument.to_string(),
            ));
        };
        let day = self.config.calendar.trading_day_of(ts);
        self.trade_seq += 1;
        let trade = self.book.apply_fill(
            &spec,
            &order.request.instrument,
            order.id,
            order.request.direction,
            order.request.offset,
            price,
            qty,
            ts,
            day,
            self.trade_seq,
            self.config.close_today_first,
        )?;
        self.last_prices
            .insert(order.request.instrument.clone(), price);
        self.mark();
        self.trade_count += 1;
        self.trade_log.push(trade.clone());
        if self.trade_log.len() > 200 {
            self.trade_log.drain(0..100);
        }
        self.accumulate_attribution(&trade);
        // 算法单父单进度：子单成交回填已成交手数与均价。
        if let Some(algo_id) = order
            .request
            .algo
            .as_deref()
            .and_then(|s| s.parse::<u64>().ok())
        {
            self.record_algo_fill(algo_id, price, qty, &spec);
        }
        // 实例级实时绩效：只有归属实例能看到自己的成交并累计盈亏。
        let slot_id = self.order_slot.get(&order.id).copied().unwrap_or(0);
        if slot_id > 0 {
            if let Some(slot) = self.slots.iter_mut().find(|s| s.id == slot_id) {
                slot.trade_count += 1;
                slot.realized = slot.realized + trade.realized_pnl;
                slot.commission = slot.commission + trade.commission;
                if let Err(e) = slot.strategy.on_trade(&mut slot.ctx, &trade) {
                    tracing::error!(instance = %slot.name, error = %e, "策略实例 on_trade 出错，已自动停用");
                    slot.enabled = false;
                    slot.last_error = Some(e.to_string());
                }
                for message in slot.ctx.take_logs() {
                    tracing::info!(ts = %ts, instance = %slot.name, "{message}");
                }
            }
        }
        Ok(())
    }

    /// 按品种累计已实现盈亏与手续费，供成本归因使用。
    pub(super) fn accumulate_attribution(&mut self, trade: &Trade) {
        let product = trade.instrument.product();
        let entry = self
            .attribution
            .entry(product.clone())
            .or_insert(ProductContribution {
                product,
                realized: Money::ZERO,
                commission: Money::ZERO,
                trade_count: 0,
            });
        entry.realized = entry.realized + trade.realized_pnl;
        entry.commission = entry.commission + trade.commission;
        entry.trade_count += 1;
    }
}
