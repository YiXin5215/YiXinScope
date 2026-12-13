//! `LiveEngine` 的empty、new、initialize等职责簇。

use super::*;

impl LiveEngine {
    /// 空会话构造：不预置任何策略实例。
    ///
    /// 实盘/模拟盘会话走这条路径：会话只负责通道、账户与行情订阅，
    /// 策略实例全部由用户在「策略实例」里手动添加，实例号从 1 起。
    pub fn empty(
        config: LiveConfig,
        specs: Arc<dyn SpecSource>,
        router: Arc<dyn OrderRouter>,
    ) -> Self {
        let initial = config.initial_balance;
        let risk = config.risk.clone().map(RiskEngine::new);
        let monitor = RiskMonitor::new(config.monitor.clone());
        LiveEngine {
            config,
            specs,
            slots: Vec::new(),
            next_slot_id: 0,
            order_slot: HashMap::new(),
            now: None,
            book: AccountBook::new(initial),
            risk,
            monitor,
            router,
            sim: None,
            orders: HashMap::new(),
            last_prices: HashMap::new(),
            stop_peak: HashMap::new(),
            stop_overrides: HashMap::new(),
            trail_peak: HashMap::new(),
            day: None,
            trade_seq: 0,
            trade_count: 0,
            trade_log: Vec::new(),
            last_reject: None,
            equity_curve: Vec::new(),
            attribution: HashMap::new(),
            gateway_costs: None,
            stopped: false,
            emergency_flattened: None,
            last_maintenance: None,
            conditional: BTreeMap::new(),
            next_conditional_id: 0,
            conditionals_restored: false,
            restored_day: None,
            last_conditional_save: None,
            pending_slot_orders: HashMap::new(),
            algo_book: AlgoBook::default(),
            algos_restored: false,
            restored_algo_day: None,
            last_algo_save: None,
            #[cfg(test)]
            maintenance_interval: MAINTENANCE_INTERVAL,
        }
    }

    /// 便捷构造：预置一个 1 号实例槽。
    ///
    /// 仅用于测试与 CLI 单策略场景；生产会话（[`Self::empty`]）不自动建策略。
    pub fn new(
        config: LiveConfig,
        specs: Arc<dyn SpecSource>,
        strategy: Box<dyn Strategy>,
        router: Arc<dyn OrderRouter>,
    ) -> Self {
        let mut engine = Self::empty(config, specs.clone(), router);
        let mut slot = StrategySlot::new("主策略", "", true, strategy, specs);
        slot.id = 1;
        engine.slots.push(slot);
        engine.next_slot_id = 1;
        engine
    }

    /// 逐槽调用策略 `on_init`；单个实例失败只停用该实例，不阻断会话。
    pub fn initialize(&mut self) -> Result<()> {
        if !self.conditionals_restored {
            self.restore_conditionals();
            self.conditionals_restored = true;
        }
        if !self.algos_restored {
            self.restore_algos();
            self.algos_restored = true;
        }
        for slot in &mut self.slots {
            if slot.inited {
                continue;
            }
            match slot.strategy.on_init(&mut slot.ctx) {
                Ok(()) => {
                    slot.inited = true;
                    slot.params = slot.strategy.params().into_iter().collect();
                }
                Err(e) => {
                    tracing::error!(instance = %slot.name, error = %e, "策略实例初始化失败，已停用");
                    slot.enabled = false;
                    slot.last_error = Some(e.to_string());
                }
            }
        }
        self.flush_all_logs();
        Ok(())
    }

    /// 手动下单/撤单的时间戳来源：最近一次事件时刻，无事件时退回本地时钟。
    pub(super) fn now(&self) -> NaiveDateTime {
        self.now
            .unwrap_or_else(|| chrono::Local::now().naive_local())
    }

    /// 收集并打印所有实例的策略日志。
    pub(super) fn flush_all_logs(&mut self) {
        for slot in &mut self.slots {
            for message in slot.ctx.take_logs() {
                tracing::info!(ts = %slot.ctx.now(), instance = %slot.name, "{message}");
            }
        }
    }

    /// 绑定模拟撮合器：每根 bar 先撮合上一根留下的挂单。
    pub fn with_sim(mut self, sim: Arc<SimRouter>) -> Self {
        self.sim = Some(sim);
        self
    }

    pub fn book(&self) -> &AccountBook {
        &self.book
    }

    pub fn is_stopped(&self) -> bool {
        self.stopped
    }

    /// 事件入口：行情、回报、成交、定时器、停止信号。
    pub fn on_event(&mut self, event: Event) -> Result<()> {
        if let Some(counters) = &self.config.counters {
            counters.inc_events();
            counters.mark_delivery();
        }
        let result = match event {
            Event::Bar(bar) => self.on_bar(&bar, self.config.bar_period),
            Event::Tick(tick) => self.on_tick(&tick),
            Event::OrderUpdate(update) => self.on_order_update(update),
            Event::Trade(trade) => self.on_trade(&trade),
            Event::Timer(ts) => self.on_timer(ts),
            Event::Stop => self.on_stop(),
        };
        if let Some(counters) = &self.config.counters {
            counters.mark_processed();
        }
        result
    }

    /// 分钟线驱动。
    ///
    /// `period` 是该 bar 的合成周期：多周期合成后同一合约会同时闭合 1m 与 5m，
    /// 只有与本会话驱动周期一致的 bar 才进入策略，避免一根 5m 内触发 5 次。
    pub(super) fn on_bar(&mut self, bar: &Bar, period: Timeframe) -> Result<()> {
        if period != self.config.bar_period {
            return Ok(());
        }
        self.enter_day(bar.trading_day);
        self.now = Some(bar.dt);
        // GTD 到期检查（bar 回放模式）：过期活动单走正常撤单流程。
        self.cancel_expired(bar.dt);

        // 先撮合上一根 bar 的挂单（成交发生在开盘，早于本根收盘信号）。
        if let Some(sim) = self.sim.clone() {
            let events = sim.on_bar(bar, self.specs.as_ref());
            for ev in events {
                self.on_event(ev)?;
            }
        }

        self.last_prices.insert(bar.instrument.clone(), bar.close);
        self.mark();
        self.refresh_day_pnl(bar.trading_day);
        self.check_monitor(bar.dt);

        let positions = self.book.positions();
        let account = self.book.account();
        for slot in &mut self.slots {
            // 未订阅该合约的实例连指标都不更新：否则脚本读到别的合约的价格。
            if !slot.accepts(&bar.instrument) {
                continue;
            }
            slot.ctx.begin_bar(bar, &positions, account);
        }
        self.sync_strategy_orders();

        // 逐槽驱动策略：单个实例出错只停用自身，不影响其他实例与会话。
        let mut requests: Vec<(u64, OrderRequest)> = Vec::new();
        let mut cancels: Vec<OrderId> = Vec::new();
        for slot in self.slots.iter_mut() {
            if !slot.enabled || !slot.accepts(&bar.instrument) {
                continue;
            }
            if let Err(e) = slot.strategy.on_bar(&mut slot.ctx, bar) {
                tracing::error!(instance = %slot.name, error = %e, "策略实例 on_bar 出错，已自动停用");
                slot.enabled = false;
                slot.last_error = Some(e.to_string());
                continue;
            }
            slot.last_active = Some(bar.dt);
            for message in slot.ctx.take_logs() {
                tracing::info!(ts = %bar.dt, instance = %slot.name, "{message}");
            }
            cancels.extend(slot.ctx.drain_cancels());
            for req in slot.ctx.drain_orders() {
                requests.push((slot.id, req));
            }
        }
        // 撤单先于新单提交：释放的资金/持仓额度供本轮新单复用。
        for id in cancels {
            if let Err(e) = self.cancel(id) {
                tracing::warn!(order_id = id, error = %e, "策略撤单失败");
            }
        }
        for (slot_id, req) in requests {
            self.submit(slot_id, req, bar.dt)?;
        }
        self.drive_algos(bar.dt, None);
        self.check_stops(bar.dt)?;
        self.record_equity(bar.trading_day);
        Ok(())
    }

    pub(super) fn on_tick(&mut self, tick: &Tick) -> Result<()> {
        self.enter_day(tick.trading_day);
        self.now = Some(tick.dt);
        self.last_prices.insert(tick.instrument.clone(), tick.last);
        // 条件单先于策略判定：触发后的报单应与本笔 tick 同周期进入市场。
        self.check_conditional(tick)?;
        // GTD 到期检查：网关活动单过期走正常撤单流程（本地 + 柜台）。
        self.cancel_expired(tick.dt);
        // 算法单：TWAP 到点切片，POV 按本 tick 盘口深度补量。
        self.drive_algos(tick.dt, Some(tick));

        // 盯市/日内风控/净值采样按节流间隔执行，避免高频 tick 逐笔全量重估；
        // 止损判断保留 tick 级，保证金熔断另有 1s 定时器兜底。
        let maintenance = self.maintenance_due();
        if maintenance {
            self.mark();
            self.refresh_day_pnl(tick.trading_day);
            self.check_monitor(tick.dt);
        }

        let positions = self.book.positions();
        let account = self.book.account();
        for slot in &mut self.slots {
            if !slot.accepts(&tick.instrument) {
                continue;
            }
            slot.ctx.begin_tick(tick, &positions, account);
        }
        self.sync_strategy_orders();

        // 逐槽驱动策略：单个实例出错只停用自身，不影响其他实例与会话。
        let mut requests: Vec<(u64, OrderRequest)> = Vec::new();
        let mut cancels: Vec<OrderId> = Vec::new();
        for slot in self.slots.iter_mut() {
            if !slot.enabled || !slot.accepts(&tick.instrument) {
                continue;
            }
            if let Err(e) = slot.strategy.on_tick(&mut slot.ctx, tick) {
                tracing::error!(instance = %slot.name, error = %e, "策略实例 on_tick 出错，已自动停用");
                slot.enabled = false;
                slot.last_error = Some(e.to_string());
                continue;
            }
            slot.last_active = Some(tick.dt);
            for message in slot.ctx.take_logs() {
                tracing::info!(ts = %tick.dt, instance = %slot.name, "{message}");
            }
            cancels.extend(slot.ctx.drain_cancels());
            for req in slot.ctx.drain_orders() {
                requests.push((slot.id, req));
            }
        }
        for id in cancels {
            if let Err(e) = self.cancel(id) {
                tracing::warn!(order_id = id, error = %e, "策略撤单失败");
            }
        }
        for (slot_id, req) in requests {
            self.submit(slot_id, req, tick.dt)?;
        }
        self.check_stops(tick.dt)?;
        if maintenance {
            self.record_equity(tick.trading_day);
        }
        Ok(())
    }

    /// 距上次盯市/风控维护是否已到节流间隔；到期则刷新计时。
    pub(super) fn maintenance_due(&mut self) -> bool {
        let now = Instant::now();
        #[cfg(test)]
        let interval = self.maintenance_interval;
        #[cfg(not(test))]
        let interval = MAINTENANCE_INTERVAL;
        let due = self
            .last_maintenance
            .map_or(true, |last| now.duration_since(last) >= interval);
        if due {
            self.last_maintenance = Some(now);
        }
        due
    }

    /// 柜台回报：按 `filled_qty` 增量入账，保证不重复、不丢失。
    pub(super) fn on_order_update(&mut self, update: OrderUpdate) -> Result<()> {
        let before = self
            .orders
            .get(&update.order_id)
            .map(|o| o.filled_qty)
            .unwrap_or(0);

        if let Some(order) = self.orders.get_mut(&update.order_id) {
            order.status = update.status;
            order.filled_qty = update.filled_qty.max(order.filled_qty);
            if let Some(p) = update.last_price {
                order.avg_fill_price = Some(p);
            }
            order.updated_at = update.ts;
            order.message = update.message.clone();
        }

        let delta = update.filled_qty - before;
        if delta > 0 {
            if let Some(order) = self.orders.get(&update.order_id).cloned() {
                // 柜台市价成交回报可能不带价格，此时本地不入账，
                // 资金与持仓由 `sync_gateway_account` 以柜台快照为准。
                match update.last_price.or(order.avg_fill_price) {
                    Some(price) => self.apply_fill(&order, price, delta, update.ts)?,
                    None => tracing::warn!(
                        order_id = update.order_id,
                        qty = delta,
                        "成交回报缺少成交价，跳过本地入账"
                    ),
                }
            }
        }

        // 订单回报只通知归属实例：策略必须能区分「被拒」和「还在路上」，
        // 但不应感知其他实例或手动单的回报。
        let slot_id = self.order_slot.get(&update.order_id).copied().unwrap_or(0);
        if slot_id > 0 {
            if let Some(slot) = self.slots.iter_mut().find(|s| s.id == slot_id) {
                if let Err(e) = slot.strategy.on_order(&mut slot.ctx, &update) {
                    tracing::error!(instance = %slot.name, error = %e, "策略实例 on_order 出错，已自动停用");
                    slot.enabled = false;
                    slot.last_error = Some(e.to_string());
                }
                for message in slot.ctx.take_logs() {
                    tracing::info!(ts = %update.ts, instance = %slot.name, "{message}");
                }
            }
        }
        Ok(())
    }

    /// 柜台成交流水：只回传给归属实例，资金口径已由 [`OrderUpdate`] 维护。
    pub(super) fn on_trade(&mut self, trade: &Trade) -> Result<()> {
        let slot_id = self.order_slot.get(&trade.order_id).copied().unwrap_or(0);
        if slot_id > 0 {
            if let Some(slot) = self.slots.iter_mut().find(|s| s.id == slot_id) {
                if let Err(e) = slot.strategy.on_trade(&mut slot.ctx, trade) {
                    tracing::error!(instance = %slot.name, error = %e, "策略实例 on_trade 出错，已自动停用");
                    slot.enabled = false;
                    slot.last_error = Some(e.to_string());
                }
                for message in slot.ctx.take_logs() {
                    tracing::info!(ts = %trade.ts, instance = %slot.name, "{message}");
                }
            }
        }
        Ok(())
    }

    pub(super) fn on_timer(&mut self, ts: NaiveDateTime) -> Result<()> {
        self.now = Some(ts);
        // 交易日以行情/柜台回报的 TradingDay 为准；本地日历只在还没有任何行情时兜底，
        // 否则两者不一致时每秒都会把交易日改回去，界面上就会来回闪。
        if self.day.is_none() {
            self.enter_day(self.config.calendar.trading_day_of(ts));
        }
        let day = self
            .day
            .unwrap_or_else(|| self.config.calendar.trading_day_of(ts));
        self.mark();
        self.refresh_day_pnl(day);
        self.check_monitor(ts);
        self.record_equity(day);
        self.drive_algos(ts, None);
        self.flush_all_logs();
        Ok(())
    }

    pub(super) fn on_stop(&mut self) -> Result<()> {
        if self.stopped {
            return Ok(());
        }
        for slot in &mut self.slots {
            if let Err(e) = slot.strategy.on_stop(&mut slot.ctx) {
                tracing::warn!(instance = %slot.name, error = %e, "实例 on_stop 出错");
            }
        }
        self.flush_all_logs();
        // 停止时撤掉所有活动委托，避免无人值守留下裸单。
        self.cancel_active_orders("引擎停止撤单");
        self.expire_algos("引擎停止，算法单失效");
        self.stopped = true;
        Ok(())
    }

    pub(super) fn enter_day(&mut self, day: NaiveDate) {
        // 交易日只向前推进：柜台行情的 TradingDay 与本地日历推算偶尔会差一天
        // （如 7x24 仿真柜台），若允许回退，交易日会在两者之间反复跳动。
        if self.day.is_some_and(|cur| day <= cur) {
            // 即使日号不再推进，也要清掉恢复快照中的跨日条件单。
            if let Some(restored) = self.restored_day.take() {
                if restored != day {
                    tracing::info!(%restored, %day, "恢复的条件单已跨日失效");
                    self.expire_conditionals("重启跨交易日，条件单失效");
                }
            }
            if let Some(restored) = self.restored_algo_day.take() {
                if restored != day {
                    tracing::info!(%restored, %day, "恢复的算法单已跨日失效");
                    self.expire_algos("重启跨交易日，算法单失效");
                }
            }
            return;
        }
        // 首次建立交易日（盘前下的条件单）不算跨日，不能当作失效单清掉。
        let rolled = self.day.is_some();
        self.day = Some(day);
        // 恢复的条件单只在快照所属交易日内有效。
        if let Some(restored) = self.restored_day.take() {
            if restored != day {
                tracing::info!(%restored, %day, "恢复的条件单已跨日失效");
                self.expire_conditionals("重启跨交易日，条件单失效");
            }
        }
        if let Some(restored) = self.restored_algo_day.take() {
            if restored != day {
                tracing::info!(%restored, %day, "恢复的算法单已跨日失效");
                self.expire_algos("重启跨交易日，算法单失效");
            }
        }
        // 条件单与 CTP 当日委托一致：跨交易日即失效，避免旧单在新交易日意外触发。
        if rolled {
            self.expire_conditionals("跨交易日，条件单失效");
            self.expire_algos("跨交易日，算法单失效");
        }
        self.book.set_day(day);
        if let Some(risk) = self.risk.as_mut() {
            risk.roll_day(day);
        }
    }

    pub(super) fn refresh_day_pnl(&mut self, day: NaiveDate) {
        if let Some(risk) = self.risk.as_mut() {
            risk.update_day_pnl(day, self.book.day_pnl());
        }
    }

    pub(super) fn mark(&mut self) {
        let specs = self.specs.clone();
        self.book.mark(&self.last_prices, specs.as_ref());
    }

    /// 记录当日净值点：同一天内覆盖为最新值，跨日追加新点。
    pub(super) fn record_equity(&mut self, day: NaiveDate) {
        let account = self.book.account();
        let point = EquitySample {
            day,
            equity: account.equity,
            balance: account.balance,
        };
        match self.equity_curve.last_mut() {
            Some(last) if last.day == day => *last = point,
            _ => {
                self.equity_curve.push(point);
                if self.equity_curve.len() > 2000 {
                    self.equity_curve.drain(0..1000);
                }
            }
        }
    }
}
