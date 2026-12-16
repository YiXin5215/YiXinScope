//! `LiveEngine` 的add_slot、remove_slot、set_slot_enabled等职责簇。

use super::*;

impl LiveEngine {
    /// 添加策略实例：分配实例号并调用 `on_init`，返回实例号。
    ///
    /// 初始化失败会返回错误且不保留该实例，调用方拿到明确失败。
    pub fn add_slot(&mut self, mut slot: StrategySlot) -> Result<u64> {
        self.next_slot_id += 1;
        slot.id = self.next_slot_id;
        slot.ctx.set_bar_period(self.config.bar_period.as_str());
        slot.strategy.on_init(&mut slot.ctx)?;
        slot.inited = true;
        slot.params = slot.strategy.params().into_iter().collect();
        let id = slot.id;
        let name = slot.name.clone();
        self.slots.push(slot);
        // 恢复的条件单按实例名重新绑定：实例号以本次会话实际分配为准。
        if let Some(orders) = self.pending_slot_orders.remove(&name) {
            for order_id in orders {
                self.order_slot.insert(order_id, id);
            }
        }
        tracing::info!(instance = %name, id, "策略实例已加入");
        Ok(id)
    }

    /// 移除实例：对旧策略调用 `on_stop` 后摘除；已有挂单/持仓不受影响。
    pub fn remove_slot(&mut self, id: u64) -> Result<()> {
        let Some(pos) = self.slots.iter().position(|s| s.id == id) else {
            return Err(EngineError::Router(format!("策略实例 #{id} 不存在")));
        };
        let mut slot = self.slots.remove(pos);
        let name = slot.name.clone();
        if let Err(e) = slot.strategy.on_stop(&mut slot.ctx) {
            tracing::warn!(instance = %name, error = %e, "实例 on_stop 出错");
        }
        for message in slot.ctx.take_logs() {
            tracing::info!(instance = %name, "{message}");
        }
        tracing::info!(instance = %name, id, "策略实例已移除");
        Ok(())
    }

    /// 启停实例：禁用后不再接收任何事件（已有持仓/挂单保持不变）。
    pub fn set_slot_enabled(&mut self, id: u64, enabled: bool) -> Result<()> {
        let Some(slot) = self.slots.iter_mut().find(|s| s.id == id) else {
            return Err(EngineError::Router(format!("策略实例 #{id} 不存在")));
        };
        slot.enabled = enabled;
        tracing::info!(instance = %slot.name, id, enabled, "策略实例启停");
        Ok(())
    }

    /// 热加载：替换实例策略并全新初始化。
    ///
    /// ctx 重建意味着指标重新预热、策略内部状态清零；实例统计同时清零。
    /// 新策略初始化失败时返回错误并保留旧策略不变。
    pub fn reload_slot(
        &mut self,
        id: u64,
        mut strategy: Box<dyn Strategy>,
        desc: impl Into<String>,
    ) -> Result<()> {
        let specs = self.specs.clone();
        let Some(slot) = self.slots.iter_mut().find(|s| s.id == id) else {
            return Err(EngineError::Router(format!("策略实例 #{id} 不存在")));
        };
        let mut ctx = StrategyCtx::with_specs(specs);
        ctx.set_bar_period(self.config.bar_period.as_str());
        strategy.on_init(&mut ctx)?;
        let _ = slot.strategy.on_stop(&mut slot.ctx);
        slot.strategy = strategy;
        slot.ctx = ctx;
        slot.desc = desc.into();
        slot.enabled = true;
        slot.inited = true;
        slot.last_error = None;
        slot.params = slot.strategy.params().into_iter().collect();
        slot.trade_count = 0;
        slot.realized = Money::ZERO;
        slot.commission = Money::ZERO;
        slot.last_active = None;
        tracing::info!(instance = %slot.name, id, "策略实例已热加载");
        Ok(())
    }

    /// 实例状态与实时绩效视图（按实例号升序）。
    pub fn strategy_instance_views(&self) -> Vec<StrategyInstanceView> {
        let mut views: Vec<StrategyInstanceView> = self
            .slots
            .iter()
            .map(|s| StrategyInstanceView {
                id: s.id,
                name: s.name.clone(),
                desc: s.desc.clone(),
                enabled: s.enabled,
                trade_count: s.trade_count,
                realized: s.realized,
                commission: s.commission,
                net: s.realized - s.commission,
                last_active: s.last_active,
                params: s.params.clone(),
                variables: s.strategy.variables(),
                last_error: s.last_error.clone(),
            })
            .collect();
        views.sort_by_key(|v| v.id);
        views
    }

    /// 把当前活动委托同步给所有实例：策略必须能区分「被拒」和「还在路上」，
    /// 否则会把未成交当成拒单，补单与随后到达的成交叠加成反向敞口。
    pub(super) fn sync_strategy_orders(&self) {
        let views: Vec<OrderView> = self
            .orders
            .values()
            // Unknown 是断线恢复后状态未定，仍算在途：它可能随时成交。
            .filter(|o| o.status.is_active() || o.status == OrderStatus::Unknown)
            .map(|o| OrderView {
                id: o.id,
                instrument: o.request.instrument.clone(),
                direction: o.request.direction,
                offset: o.request.offset,
                price: o.request.price,
                qty: o.request.qty,
                filled_qty: o.filled_qty,
                status: o.status,
            })
            .collect();
        for slot in &self.slots {
            slot.ctx.set_active_orders(views.clone());
        }
    }
}
