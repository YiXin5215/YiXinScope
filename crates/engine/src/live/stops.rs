//! `LiveEngine` 的set_position_stop、position_stop_views、check_stops等职责簇。

use super::*;

impl LiveEngine {
    /// 设置/清除某「合约 + 方向」的独立止损止盈；全 0 表示清除覆盖。
    pub fn set_position_stop(
        &mut self,
        instrument: InstrumentId,
        side: Side,
        levels: Option<crate::stop::StopLevels>,
    ) {
        let key = (instrument, side);
        match levels.filter(|l| l.is_enabled()) {
            Some(levels) => {
                self.stop_overrides.insert(key.clone(), levels);
            }
            None => {
                self.stop_overrides.remove(&key);
            }
        }
        // 阈值变化后旧的移动止损峰值不再有效。
        self.stop_peak.remove(&key);
    }

    /// 生成每个持仓的生效止损止盈视图。
    pub(super) fn position_stop_views(&self) -> Vec<PositionStopView> {
        self.book
            .positions()
            .iter()
            .map(|p| {
                let key = (p.instrument.clone(), p.side);
                let overridden = self.stop_overrides.contains_key(&key);
                let (stop_loss_ticks, take_profit_ticks, trailing_ticks) =
                    match self.stop_overrides.get(&key) {
                        Some(levels) => (
                            levels.stop_loss_ticks,
                            levels.take_profit_ticks,
                            levels.trailing_ticks,
                        ),
                        None => self.config.stop_rules.levels_for(&p.instrument.product()),
                    };
                PositionStopView {
                    instrument: p.instrument.clone(),
                    side: p.side,
                    stop_loss_ticks,
                    take_profit_ticks,
                    trailing_ticks,
                    overridden,
                }
            })
            .collect()
    }

    /// 止损止盈检查：遍历持仓，触发则强制市价平仓。
    pub(super) fn check_stops(&mut self, ts: NaiveDateTime) -> Result<()> {
        if self.config.stop_rules.is_disabled() && self.stop_overrides.is_empty() {
            return Ok(());
        }
        let rules = self.config.stop_rules.clone();

        // 清理已平仓（合约 + 方向）的移动止损峰值。
        let active: HashSet<(InstrumentId, Side)> = self
            .book
            .positions()
            .iter()
            .map(|p| (p.instrument.clone(), p.side))
            .collect();
        self.stop_peak.retain(|key, _| active.contains(key));

        let positions = self.book.positions();
        let mut closes: Vec<(InstrumentId, Side, i64)> = Vec::new();
        for pos in &positions {
            let Some(spec) = self.specs.spec(&pos.instrument) else {
                continue;
            };
            let Some(last) = self.last_prices.get(&pos.instrument).copied() else {
                continue;
            };
            if last.ticks() <= 0 {
                continue;
            }
            // 已有策略/手动挂出的平仓单时跳过，避免重复平仓。
            if self.has_pending_close(&pos.instrument, pos.side) {
                continue;
            }

            let entry = Price::from_f64(pos.avg_price, spec.tick_size);
            let pnl_ticks = (last.ticks() - entry.ticks()) * pos.side.sign();
            let key = (pos.instrument.clone(), pos.side);
            let (stop_loss, take_profit, trailing) = match self.stop_overrides.get(&key) {
                Some(levels) => (
                    levels.stop_loss_ticks,
                    levels.take_profit_ticks,
                    levels.trailing_ticks,
                ),
                None => rules.levels_for(&pos.instrument.product()),
            };
            if stop_loss <= 0 && take_profit <= 0 && trailing <= 0 {
                continue;
            }

            let mut triggered = false;
            if stop_loss > 0 && pnl_ticks <= -stop_loss {
                triggered = true;
            }
            if !triggered && take_profit > 0 && pnl_ticks >= take_profit {
                triggered = true;
            }
            if !triggered && trailing > 0 {
                let peak = self.stop_peak.entry(key).or_insert(pnl_ticks);
                *peak = (*peak).max(pnl_ticks);
                if pnl_ticks <= *peak - trailing {
                    triggered = true;
                }
            }
            if triggered {
                closes.push((pos.instrument.clone(), pos.side, pos.qty()));
            }
        }

        for (instrument, side, qty) in closes {
            self.force_close(&instrument, side, qty, ts)?;
        }
        Ok(())
    }

    /// 该合约方向是否已存在未成交的平仓委托。
    ///
    /// 本地条件单不计入：它尚未发往市场，不应阻止止损强平。
    pub(super) fn has_pending_close(&self, instrument: &InstrumentId, side: Side) -> bool {
        let dir = match side {
            Side::Long => Direction::Sell,
            Side::Short => Direction::Buy,
        };
        self.orders.values().any(|o| {
            o.request.instrument == *instrument
                && o.request.direction == dir
                && o.request.offset.is_close()
                && o.status.is_active()
                && !self.conditional.contains_key(&o.id)
        })
    }

    /// 强制市价平仓：绕过事前风控的频控/熔断（止损是风控的执行，不应被拦截）。
    pub(super) fn force_close(
        &mut self,
        instrument: &InstrumentId,
        side: Side,
        qty: i64,
        ts: NaiveDateTime,
    ) -> Result<()> {
        let direction = match side {
            Side::Long => Direction::Sell,
            Side::Short => Direction::Buy,
        };
        let mut req = OrderRequest::market(instrument.clone(), direction, Offset::Close, qty);
        // 与手动市价单同一保护口径：有最新价时换成「最新价 ± N tick」限价。
        if let Some(last) = self.last_prices.get(instrument).copied() {
            protect_market_order(&mut req, last, self.config.market_protect_ticks);
        }
        let id = self
            .router
            .place_order(req.clone())
            .map_err(|e| EngineError::Router(e.to_string()))?;
        self.orders.insert(
            id,
            Order {
                id,
                request: req,
                order_ref: format!("{id:06}"),
                order_sys_id: None,
                status: OrderStatus::Submitted,
                filled_qty: 0,
                avg_fill_price: None,
                created_at: ts,
                updated_at: ts,
                message: Some("止损止盈触发".into()),
            },
        );
        tracing::warn!(%instrument, ?side, qty, "止损止盈触发，市价平仓");
        Ok(())
    }
}
