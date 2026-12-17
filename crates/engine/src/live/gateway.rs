//! `LiveEngine` 的sync_gateway_account、adjust_gateway_account、set_gateway_halt等职责簇。

use super::*;

impl LiveEngine {
    /// 用柜台资金与持仓覆盖本地账户簿（CTP 会话周期调用）。
    ///
    /// 期权买方做市值回补：柜台对买方持仓只记现金（权利金付完即从静态权益
    /// 中扣光，`position_profit` 恒为 0），期权市值完全不体现在权益里。
    /// 这里把买方持仓的权利金成本（均价 × 乘数 × 手数）加回 `balance`，
    /// 与本地账本「买方按成本持有资产」的口径对齐；之后 `mark()` 正常叠加
    /// (最新价 − 均价) 的价差浮盈，权益 = 现金 + 期权市值。平仓后持仓消失，
    /// 回补项随之归零，柜台权益已含卖出权利金，口径连续。
    pub fn sync_gateway_account(&mut self, mut account: Account, positions: Vec<Position>) {
        let mut premium = Money::ZERO;
        for p in &positions {
            if p.side != Side::Long || p.qty() == 0 {
                continue;
            }
            let Some(spec) = self.specs.spec(&p.instrument) else {
                continue;
            };
            if !spec.is_option() {
                continue;
            }
            premium += Money::from_yuan(p.avg_price * spec.multiplier as f64 * p.qty() as f64);
        }
        if premium > Money::ZERO {
            account.balance += premium;
            account.recompute_equity();
        }
        // 柜台值是成本口径的权威来源；本地累计随后会被清零，故先记下基准。
        self.gateway_costs = Some((account.commission, account.realized_pnl));
        self.book.sync_from_gateway(account, positions);
        self.mark();
    }

    /// 柜台资金快照的展示口径修正（不写账本）。
    ///
    /// 柜台权益不含期权买方市值、`position_profit` 对买方恒为 0，界面上直接
    /// 展示柜台快照会少掉整块权利金市值（表现为权益算不平、期权浮盈恒为 0）。
    /// 这里按本地最新价把买方市值补进 `balance`/`unrealized_pnl`/`frozen`，
    /// 与 [`Self::sync_gateway_account`] 的账本口径保持一致；期货持仓仍沿用
    /// 柜台的浮动盈亏，避免本地没收到行情时把已实现的柜台浮盈抹成 0。
    pub fn adjust_gateway_account(&self, account: &mut Account, positions: &[Position]) {
        let mut changed = false;
        for p in positions {
            if p.side != Side::Long || p.qty() <= 0 {
                continue;
            }
            let Some(spec) = self.specs.spec(&p.instrument) else {
                continue;
            };
            if !spec.is_option() {
                continue;
            }
            let price = self
                .last_prices
                .get(&p.instrument)
                .map(|p| p.to_f64(spec.tick_size))
                .unwrap_or(p.avg_price);
            let cost = Money::from_yuan(p.avg_price * spec.multiplier as f64 * p.qty() as f64);
            let market = spec.notional(Price::from_f64(price, spec.tick_size), p.qty());
            account.balance += cost;
            // 用本地盯市价差替换柜台对该腿的浮盈，避免柜台已计入时重复累加。
            account.unrealized_pnl += market - cost - p.float_pnl;
            account.frozen += market;
            changed = true;
        }
        if changed {
            account.recompute_equity();
        }
    }

    /// 柜台连接状态变化时暂停/恢复开仓：`Some(reason)` 暂停，`None` 恢复。
    ///
    /// 与日内亏损熔断相互独立：恢复只解除柜台断线造成的熔断。
    pub fn set_gateway_halt(&mut self, reason: Option<String>) {
        let Some(risk) = self.risk.as_mut() else {
            return;
        };
        match reason {
            Some(reason) => {
                risk.halt_with(yixin_scope_risk::HaltSource::External, reason);
            }
            None => {
                risk.resume(yixin_scope_risk::HaltSource::External);
            }
        }
    }

    /// 接管柜台侧已有、本地不认识的委托（重启后或其它终端下的单）。
    ///
    /// 只新增、不覆盖本地已有的委托：本地成交要靠 `OrderUpdate` 的增量记账，
    /// 若用柜台口径覆盖 `filled_qty`，下一次回报的增量会被吞掉。
    pub fn adopt_gateway_orders(&mut self, orders: &[Order]) {
        for order in orders {
            if !self.orders.contains_key(&order.id) {
                tracing::info!(
                    order_id = order.id,
                    order_ref = %order.order_ref,
                    instrument = %order.request.instrument,
                    "接管柜台委托"
                );
                self.orders.insert(order.id, order.clone());
            }
        }
    }
}
