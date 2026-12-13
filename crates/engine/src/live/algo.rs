//! `LiveEngine` 的spawn_algo、cancel_algo、resume_algo等职责簇。

use super::*;

impl LiveEngine {
    /// 创建算法单并立即评估首刀，返回父单号。
    pub fn spawn_algo(&mut self, req: AlgoRequest) -> Result<u64> {
        if req.total_qty <= 0 {
            return Err(EngineError::Router("算法单总量必须大于 0".into()));
        }
        if req.instrument.is_continuous() {
            return Err(EngineError::Router(
                "算法单需要具体合约，不支持主力连续代码".into(),
            ));
        }
        if self.specs.spec(&req.instrument).is_none() {
            return Err(EngineError::MissingSpec(req.instrument.to_string()));
        }
        req.kind.validate().map_err(EngineError::Router)?;
        self.algo_book.next_id += 1;
        let id = self.algo_book.next_id;
        let now = self.now();
        self.algo_book.algos.push(ActiveAlgo {
            id,
            instrument: req.instrument,
            side: req.side,
            offset: req.offset,
            total_qty: req.total_qty,
            filled_qty: 0,
            filled_value: 0.0,
            kind: req.kind,
            next_slice_at: now,
            slices_sent: 0,
            children: Vec::new(),
            done_reason: None,
        });
        tracing::info!(algo_id = id, "算法单已创建");
        self.save_algos();
        self.drive_algos(now, None);
        Ok(id)
    }

    /// 撤销算法单：撤掉全部活动子单并标记 canceled；已成交部分保留。
    pub fn cancel_algo(&mut self, id: u64) -> Result<()> {
        let children = self
            .algo_book
            .find(id)
            .map(|a| a.children.clone())
            .ok_or_else(|| EngineError::Router(format!("算法单 #{id} 不存在")))?;
        for child in children {
            if let Err(e) = self.cancel(child) {
                tracing::warn!(algo_id = id, order_id = child, error = %e, "算法子单撤单失败");
            }
        }
        if let Some(algo) = self.algo_book.find_mut(id) {
            if algo.is_live() {
                algo.done_reason = Some("canceled".into());
            }
        }
        tracing::info!(algo_id = id, "算法单已撤销");
        self.save_algos();
        Ok(())
    }

    /// 恢复挂起的算法单：清除 halted 标记并从当前时刻重新排程。
    pub fn resume_algo(&mut self, id: u64) -> Result<()> {
        let now = self.now();
        let algo = self
            .algo_book
            .find_mut(id)
            .ok_or_else(|| EngineError::Router(format!("算法单 #{id} 不存在")))?;
        match algo.done_reason.as_deref() {
            Some(reason) if reason.starts_with("halted") => {
                algo.done_reason = None;
                algo.next_slice_at = now;
            }
            _ => {
                return Err(EngineError::Router(format!(
                    "算法单 #{id} 当前不是挂起状态，无法恢复"
                )));
            }
        }
        tracing::info!(algo_id = id, "算法单已恢复");
        self.save_algos();
        self.drive_algos(now, None);
        Ok(())
    }

    /// 算法单视图（按父单号升序）。
    pub fn algo_views(&self) -> Vec<AlgoView> {
        self.algo_book.algos.iter().map(ActiveAlgo::view).collect()
    }

    /// 驱动全部算法单：TWAP 按时间切片，POV 按盘口深度补量。
    ///
    /// 熔断期间只暂停切片，不撤子单；子单被风控拒绝则父单挂起等人工恢复。
    pub(super) fn drive_algos(&mut self, ts: NaiveDateTime, tick: Option<&Tick>) {
        if self.algo_book.algos.is_empty() {
            return;
        }
        if self.risk.as_ref().is_some_and(|r| r.is_halted()) {
            return;
        }
        let inflight = self.algo_book.inflight(&self.orders);
        let lasts = self.last_prices.clone();
        let protect = self.config.market_protect_ticks;
        let mut plans: Vec<(u64, OrderRequest)> = Vec::new();
        let mut finishes: Vec<(u64, String)> = Vec::new();

        for algo in self.algo_book.algos.iter_mut() {
            if algo.done_reason.is_some() {
                continue;
            }
            let remaining = algo.total_qty - algo.filled_qty;
            if remaining <= 0 {
                finishes.push((algo.id, "completed".into()));
                continue;
            }
            let in_flight = *inflight.get(&algo.id).unwrap_or(&0);
            match algo.kind.clone() {
                AlgoKind::Twap {
                    slices,
                    interval_secs,
                } => {
                    if algo.slices_sent >= slices {
                        if in_flight == 0 {
                            finishes.push((algo.id, "completed".into()));
                        }
                        continue;
                    }
                    if ts < algo.next_slice_at {
                        continue;
                    }
                    let slices_left = slices - algo.slices_sent;
                    let Some(qty) = twap_slice_qty(
                        algo.total_qty,
                        algo.filled_qty,
                        in_flight,
                        slices,
                        slices_left,
                    ) else {
                        continue;
                    };
                    let last = lasts.get(&algo.instrument).copied();
                    plans.push((algo.id, build_algo_child(algo, qty, last, protect)));
                    algo.slices_sent += 1;
                    algo.next_slice_at = next_twap_at(ts, interval_secs);
                }
                AlgoKind::Pov { participation_pct } => {
                    let Some(t) = tick.filter(|t| t.instrument == algo.instrument) else {
                        continue;
                    };
                    // 同一时刻只挂一笔子单：盘口深度逐 tick 变化，连续补量会重复吃深度。
                    if in_flight > 0 {
                        continue;
                    }
                    let opponent: i64 = match algo.side {
                        Side::Long => t.asks.iter().map(|l| l.volume).sum(),
                        Side::Short => t.bids.iter().map(|l| l.volume).sum(),
                    };
                    let Some(qty) = pov_slice_qty(remaining, opponent, participation_pct) else {
                        continue;
                    };
                    plans.push((algo.id, build_algo_child(algo, qty, Some(t.last), protect)));
                }
            }
        }

        for (id, reason) in finishes {
            self.finish_algo(id, &reason);
        }
        let had_plans = !plans.is_empty();
        for (id, req) in plans {
            match self.submit(0, req, ts) {
                Ok(Some(child)) => {
                    if let Some(algo) = self.algo_book.find_mut(id) {
                        algo.children.push(child);
                    }
                    if let Some(counters) = &self.config.counters {
                        counters.inc_algo_children();
                    }
                }
                Ok(None) => {
                    let reason = self
                        .last_reject
                        .clone()
                        .unwrap_or_else(|| "未知原因".into());
                    self.halt_algo(id, &reason);
                }
                Err(e) => {
                    self.halt_algo(id, &e.to_string());
                }
            }
        }
        if had_plans {
            self.save_algos_throttled();
        }
    }

    /// 子单成交回填父单进度（由 [`Self::apply_fill`] 调用）。
    pub(super) fn record_algo_fill(
        &mut self,
        algo_id: u64,
        price: Price,
        qty: i64,
        spec: &yixin_core::InstrumentSpec,
    ) {
        let value = price.to_f64(spec.tick_size) * qty as f64;
        let mut completed = false;
        if let Some(algo) = self.algo_book.find_mut(algo_id) {
            algo.filled_qty += qty;
            algo.filled_value += value;
            if algo.filled_qty >= algo.total_qty && algo.done_reason.is_none() {
                algo.done_reason = Some("completed".into());
                completed = true;
            }
        }
        if completed {
            tracing::info!(algo_id, "算法单全部成交");
        }
        self.save_algos_throttled();
    }

    /// 父单收口（完成 / 失效），保留在列表里可追溯。
    pub(super) fn finish_algo(&mut self, id: u64, reason: &str) {
        if let Some(algo) = self.algo_book.find_mut(id) {
            if algo.done_reason.is_none() {
                algo.done_reason = Some(reason.to_string());
                tracing::info!(algo_id = id, reason, "算法单结束");
            }
        }
        self.save_algos_throttled();
    }

    /// 子单被拒：父单挂起并保留剩余量，等人工恢复。
    pub(super) fn halt_algo(&mut self, id: u64, reason: &str) {
        let reason = format!("halted:{reason}");
        if let Some(algo) = self.algo_book.find_mut(id) {
            algo.done_reason = Some(reason.clone());
            tracing::warn!(algo_id = id, %reason, "算法单已挂起");
        }
        self.save_algos();
    }

    /// 紧急场景批量挂起（人工急停）：避免解除急停后算法单自动补砸。
    pub(super) fn halt_all_algos(&mut self, reason: &str) {
        let reason = format!("halted:{reason}");
        let mut changed = false;
        for algo in self.algo_book.algos.iter_mut() {
            if algo.done_reason.is_none() {
                algo.done_reason = Some(reason.clone());
                changed = true;
            }
        }
        if changed {
            self.save_algos();
        }
    }

    /// 失效全部算法单并落盘（跨日、引擎停止）。
    pub(super) fn expire_algos(&mut self, message: &str) {
        if self.algo_book.algos.is_empty() {
            return;
        }
        for algo in self.algo_book.algos.iter_mut() {
            // 挂起也算未终结：跨日后同样失效，避免人工恢复时又按旧计划切片。
            if algo.is_live() {
                algo.done_reason = Some(format!("canceled:{message}"));
            }
        }
        self.save_algos();
    }

    /// 算法单快照原子落盘（只保留仍存活或挂起的父单）。
    pub(super) fn save_algos(&mut self) {
        let Some(path) = self.config.algo_file.clone() else {
            return;
        };
        let snapshot = AlgoSnapshot {
            version: ALGO_SNAPSHOT_VERSION,
            trading_day: self
                .day
                .or_else(|| Some(self.config.calendar.trading_day_of(self.now()))),
            next_id: self.algo_book.next_id,
            items: self
                .algo_book
                .algos
                .iter()
                .filter(|a| a.is_live())
                .cloned()
                .collect(),
        };
        let bytes = match serde_json::to_vec_pretty(&snapshot) {
            Ok(bytes) => bytes,
            Err(e) => {
                tracing::warn!(error = %e, "算法单快照序列化失败");
                return;
            }
        };
        if let Some(dir) = path.parent() {
            if let Err(e) = std::fs::create_dir_all(dir) {
                tracing::warn!(dir = %dir.display(), error = %e, "算法单快照目录创建失败");
                return;
            }
        }
        let tmp = path.with_extension("json.tmp");
        if let Err(e) = std::fs::write(&tmp, bytes).and_then(|_| std::fs::rename(&tmp, &path)) {
            tracing::warn!(path = %path.display(), error = %e, "算法单快照落盘失败");
            return;
        }
        self.last_algo_save = Some(Instant::now());
    }

    pub(super) fn save_algos_throttled(&mut self) {
        let due = self
            .last_algo_save
            .is_none_or(|last| last.elapsed() >= ALGO_SAVE_INTERVAL);
        if due {
            self.save_algos();
        }
    }

    /// 从磁盘恢复算法单；跨日失效在首个行情事件进入 [`Self::enter_day`] 时判定。
    pub(super) fn restore_algos(&mut self) {
        let Some(path) = self.config.algo_file.clone() else {
            return;
        };
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e, "算法单快照读取失败");
                return;
            }
        };
        let snapshot: AlgoSnapshot = match serde_json::from_str(&text) {
            Ok(snapshot) => snapshot,
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e, "算法单快照解析失败，已忽略");
                return;
            }
        };
        if snapshot.version != ALGO_SNAPSHOT_VERSION {
            tracing::warn!(version = snapshot.version, "算法单快照版本不匹配，已忽略");
            return;
        }
        let Some(day) = snapshot.trading_day else {
            tracing::warn!(path = %path.display(), "算法单快照缺少交易日，已忽略");
            return;
        };
        let mut restored = 0usize;
        for algo in snapshot.items {
            if !algo.is_live() {
                continue;
            }
            self.algo_book.next_id = self.algo_book.next_id.max(algo.id);
            self.algo_book.algos.push(algo);
            restored += 1;
        }
        self.algo_book.next_id = self.algo_book.next_id.max(snapshot.next_id);
        if restored == 0 {
            return;
        }
        self.restored_algo_day = Some(day);
        tracing::info!(count = restored, %day, path = %path.display(), "算法单已恢复");
    }
}

/// 构造算法单子单：有最新价时用「最新价 ± 保护 tick」的限价，否则退回市价。
fn build_algo_child(
    algo: &ActiveAlgo,
    qty: i64,
    last: Option<Price>,
    protect_ticks: i64,
) -> OrderRequest {
    let direction = algo.direction();
    let mut req = match (protect_ticks > 0, last) {
        (true, Some(last)) => {
            let ticks = match direction {
                Direction::Buy => last.ticks().saturating_add(protect_ticks),
                Direction::Sell => last.ticks().saturating_sub(protect_ticks).max(1),
            };
            OrderRequest::limit(
                algo.instrument.clone(),
                direction,
                algo.offset,
                Price(ticks),
                qty,
            )
        }
        _ => OrderRequest::market(algo.instrument.clone(), direction, algo.offset, qty),
    };
    req.algo = Some(algo.id.to_string());
    req
}
