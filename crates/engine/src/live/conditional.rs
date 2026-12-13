//! `LiveEngine` 的restore_conditionals、save_conditionals、save_conditionals_throttled等职责簇。

use super::*;

impl LiveEngine {
    /// 从磁盘恢复本地条件单。
    ///
    /// 恢复不按本机时钟过滤：快照里的交易日会在首个行情事件进入
    /// [`Self::enter_day`] 时校验，跨日即整批失效，与 CTP 当日委托一致。
    pub(super) fn restore_conditionals(&mut self) {
        let Some(path) = self.config.conditional_file.clone() else {
            return;
        };
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e, "条件单快照读取失败");
                return;
            }
        };
        let snapshot: ConditionalSnapshot = match serde_json::from_str(&text) {
            Ok(snapshot) => snapshot,
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e, "条件单快照解析失败，已忽略");
                return;
            }
        };
        if snapshot.version != CONDITIONAL_SNAPSHOT_VERSION {
            tracing::warn!(
                version = snapshot.version,
                expected = CONDITIONAL_SNAPSHOT_VERSION,
                "条件单快照版本不匹配，已忽略"
            );
            return;
        }
        let Some(day) = snapshot.trading_day else {
            tracing::warn!(path = %path.display(), "条件单快照缺少交易日，已忽略");
            return;
        };
        let mut restored = 0usize;
        let mut max_seq = snapshot.next_id;
        for item in snapshot.items {
            let id = item.order.id;
            if !item.order.request.order_type.is_conditional()
                || !item.order.status.is_active()
                || self.orders.contains_key(&id)
            {
                continue;
            }
            max_seq = max_seq.max(id.saturating_sub(LOCAL_CONDITIONAL_ID_BASE));
            self.order_slot.insert(id, item.slot);
            if let Some(name) = item.slot_name {
                self.pending_slot_orders.entry(name).or_default().push(id);
            }
            if let Some(peak) = item.trail_peak {
                self.trail_peak.insert(id, peak);
            }
            self.orders.insert(id, item.order.clone());
            self.conditional.insert(id, item.order);
            restored += 1;
        }
        if restored == 0 {
            return;
        }
        self.next_conditional_id = self.next_conditional_id.max(max_seq);
        self.restored_day = Some(day);
        tracing::info!(count = restored, %day, path = %path.display(), "本地条件单已恢复");
    }

    /// 条件单快照原子落盘（临时文件 + rename）。
    pub(super) fn save_conditionals(&mut self) {
        let Some(path) = self.config.conditional_file.clone() else {
            return;
        };
        let snapshot = ConditionalSnapshot {
            version: CONDITIONAL_SNAPSHOT_VERSION,
            trading_day: self
                .day
                .or_else(|| Some(self.config.calendar.trading_day_of(self.now()))),
            next_id: self.next_conditional_id,
            items: self
                .conditional
                .iter()
                .map(|(id, order)| ConditionalItem {
                    order: order.clone(),
                    slot: self.order_slot.get(id).copied().unwrap_or(0),
                    slot_name: self
                        .order_slot
                        .get(id)
                        .and_then(|slot| self.slots.iter().find(|s| s.id == *slot))
                        .map(|s| s.name.clone()),
                    trail_peak: self.trail_peak.get(id).copied(),
                })
                .collect(),
        };
        let bytes = match serde_json::to_vec_pretty(&snapshot) {
            Ok(bytes) => bytes,
            Err(e) => {
                tracing::warn!(error = %e, "条件单快照序列化失败");
                return;
            }
        };
        if let Some(dir) = path.parent() {
            if let Err(e) = std::fs::create_dir_all(dir) {
                tracing::warn!(dir = %dir.display(), error = %e, "条件单快照目录创建失败");
                return;
            }
        }
        let tmp = path.with_extension("json.tmp");
        if let Err(e) = std::fs::write(&tmp, bytes).and_then(|_| std::fs::rename(&tmp, &path)) {
            tracing::warn!(path = %path.display(), error = %e, "条件单快照落盘失败");
            return;
        }
        self.last_conditional_save = Some(Instant::now());
    }

    /// 移动止损改价触发的节流落盘：1 秒内最多一次。
    pub(super) fn save_conditionals_throttled(&mut self) {
        let due = self
            .last_conditional_save
            .is_none_or(|last| last.elapsed() >= CONDITIONAL_SAVE_INTERVAL);
        if due {
            self.save_conditionals();
        }
    }

    /* ------------------------- 算法单（TWAP / POV） ------------------------- */

    /// 清空全部本地条件单并落盘（跨日失效、急停等场景共用）。
    pub(super) fn expire_conditionals(&mut self, message: &str) {
        if self.conditional.is_empty() {
            return;
        }
        let ts = self.now();
        let stale: Vec<OrderId> = self.conditional.keys().copied().collect();
        for id in stale {
            self.conditional.remove(&id);
            if let Some(order) = self.orders.get_mut(&id) {
                order.status = OrderStatus::Canceled;
                order.updated_at = ts;
                order.message = Some(message.to_string());
            }
        }
        self.save_conditionals();
    }

    /// 本地条件单触发检查：最新价触及触发价时转为市价/限价报单。
    ///
    /// 触发后原条件单终结为 Canceled（保留在订单列表里可追溯），
    /// 新单由 [`Self::submit`] 重新走风控与网关，因此仍受所有风控约束。
    pub(super) fn check_conditional(&mut self, tick: &Tick) -> Result<()> {
        if self.conditional.is_empty() {
            return Ok(());
        }
        // 移动止损与 GID：先更新触发价（多头抬升/空头下移），再统一判定触发。
        // 极值按订单号记录在 trail_peak，与账户级持仓峰值 stop_peak 互不混用。
        let mut expired: Vec<OrderId> = Vec::new();
        let mut price_moved = false;
        let mut structural = false;
        for (id, order) in self.conditional.iter_mut() {
            if order.request.instrument != tick.instrument {
                continue;
            }
            // GTD：本地条件单同样遵守有效期，到期静默撤销。
            if let Some(vu) = order.request.valid_until {
                if vu <= tick.dt {
                    expired.push(*id);
                    continue;
                }
            }
            let Some(trail) = order.request.trailing_ticks else {
                continue;
            };
            if trail <= 0 || order.request.stop_price.is_none() {
                continue;
            }
            let direction = order.request.direction;
            let extreme = match self.trail_peak.get(id) {
                Some(e) => match direction {
                    Direction::Sell => (*e).max(tick.last.ticks()),
                    Direction::Buy => (*e).min(tick.last.ticks()),
                },
                None => tick.last.ticks(),
            };
            self.trail_peak.insert(*id, extreme);
            // 触发价跟随极值移动：只收紧、永不放宽。
            let want = match direction {
                Direction::Sell => extreme - trail,
                Direction::Buy => extreme + trail,
            };
            let should_move = match direction {
                Direction::Sell => want > order.request.stop_price.unwrap().ticks(),
                Direction::Buy => want < order.request.stop_price.unwrap().ticks(),
            };
            if should_move {
                let moved = Price(want);
                order.request.stop_price = Some(moved);
                // orders 里的挂单同步更新触发价，保证快照/UI 口径一致。
                if let Some(o) = self.orders.get_mut(id) {
                    o.request.stop_price = Some(moved);
                }
                price_moved = true;
            }
        }
        // GTD 到期撤销：条件单从本地与订单簿同步终结，极值随之清理。
        for id in expired {
            self.conditional.remove(&id);
            self.trail_peak.remove(&id);
            if let Some(o) = self.orders.get_mut(&id) {
                o.status = OrderStatus::Canceled;
                o.updated_at = tick.dt;
                o.message = Some("GTD 有效期已过".into());
            }
            tracing::info!(order_id = id, "条件单 GTD 到期撤销");
            structural = true;
        }
        let ids: Vec<OrderId> = self
            .conditional
            .iter()
            .filter(|(_, o)| o.request.instrument == tick.instrument)
            .filter(|(_, o)| match o.request.stop_price {
                Some(stop) => match o.request.direction {
                    Direction::Buy => tick.last.ticks() >= stop.ticks(),
                    Direction::Sell => tick.last.ticks() <= stop.ticks(),
                },
                None => false,
            })
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            structural = true;
            let Some(order) = self.conditional.remove(&id) else {
                continue;
            };
            self.trail_peak.remove(&id);
            if let Some(o) = self.orders.get_mut(&id) {
                o.status = OrderStatus::Canceled;
                o.updated_at = tick.dt;
                o.message = Some(format!("条件已触发 @{}，转报中", tick.last.ticks()));
            }
            let Some(req) = order.request.triggered() else {
                continue;
            };
            tracing::info!(
                order_id = id,
                instrument = %req.instrument,
                trigger = tick.last.ticks(),
                "条件单触发，转报"
            );
            // 归属实例跟随原条件单；转报可能被风控/网关拦下，把结果写回原单。
            let slot_id = self.order_slot.get(&id).copied().unwrap_or(0);
            let note = match self.submit(slot_id, req, tick.dt) {
                Ok(Some(new_id)) => {
                    format!("条件已触发 @{}，转报 #{new_id}", tick.last.ticks())
                }
                Ok(None) => format!(
                    "条件已触发 @{}，转报被拒：{}",
                    tick.last.ticks(),
                    self.last_reject.as_deref().unwrap_or("未知原因")
                ),
                Err(e) => format!("条件已触发 @{}，转报失败：{e}", tick.last.ticks()),
            };
            if let Some(o) = self.orders.get_mut(&id) {
                o.message = Some(note);
            }
        }
        if structural {
            self.save_conditionals();
        } else if price_moved {
            self.save_conditionals_throttled();
        }
        Ok(())
    }
}
