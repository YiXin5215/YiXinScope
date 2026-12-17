//! `LiveEngine` 的check_monitor、group_exposures、maybe_emergency_flatten等职责簇。

use super::*;

impl LiveEngine {
    /// 独立风控评估：不依赖策略代码，按账户快照检查保证金、敞口与集中度。
    ///
    /// 出现危险级保证金占用时直接熔断（只停开仓，平仓仍放行）。
    pub(super) fn check_monitor(&mut self, ts: NaiveDateTime) {
        let positions = self.book.positions();
        let daily_loss_limit = self
            .risk
            .as_ref()
            .map(|r| Money::from_yuan(r.limits().max_daily_loss))
            .unwrap_or(Money::ZERO);
        // 按板块聚合保证金：品种 → 板块来自配置，未配置的归入「未分类」。
        let mut by_sector: HashMap<String, Money> = HashMap::new();
        for pos in &positions {
            let product = pos.instrument.product();
            let sector = self
                .config
                .sectors
                .get(&product)
                .cloned()
                .unwrap_or_else(|| "未分类".into());
            let margin = Money::from_yuan(pos.margin.yuan().abs());
            *by_sector.entry(sector).or_insert(Money::ZERO) += margin;
        }
        let sector_margin: Vec<(String, Money)> = by_sector.into_iter().collect();
        let equity = self.book.account().equity.yuan();
        let group_exposures = self.group_exposures(&positions);
        let mut alerts = {
            let input = MonitorInput {
                now: ts,
                account: self.book.account(),
                positions: &positions,
                last_prices: &self.last_prices,
                specs: self.specs.as_ref(),
                day_pnl: self.book.day_pnl(),
                daily_loss_limit,
                sector_margin: &sector_margin,
            };
            self.monitor.evaluate(&input)
        };
        // 组级预算评估：与账户级告警合并，同一快照对外展示。
        if !group_exposures.is_empty() {
            alerts.extend(self.monitor.evaluate_groups(ts, equity, &group_exposures));
        }

        for alert in &alerts {
            match alert.level {
                yixin_scope_risk::AlertLevel::Critical => {
                    tracing::error!(code = ?alert.code, "{}", alert.message);
                }
                yixin_scope_risk::AlertLevel::Warning => {
                    tracing::warn!(code = ?alert.code, "{}", alert.message);
                }
                yixin_scope_risk::AlertLevel::Info => {
                    tracing::info!(code = ?alert.code, "{}", alert.message);
                }
            }
        }

        if RiskMonitor::has_margin_critical(&alerts) {
            if let Some(risk) = self.risk.as_mut() {
                risk.halt_with(
                    yixin_scope_risk::HaltSource::Margin,
                    "保证金占用率达到危险阈值，已停止开仓",
                );
            }
        } else if self
            .risk
            .as_ref()
            .is_some_and(|r| r.is_halted_by(yixin_scope_risk::HaltSource::Margin))
        {
            // 占用率回落到阈值以下（如主动减仓）时自动解除保证金熔断；
            // 不能依赖告警列表：同类告警有冷却期，冷却期内不会重现。
            if let Some(risk) = self.risk.as_mut() {
                risk.resume(yixin_scope_risk::HaltSource::Margin);
            }
        }
        // 组合预算：组内保证金/名义敞口越界时停止开仓，越界消失后自动解除。
        let group_breach = RiskMonitor::has_group_breach(&alerts);
        if let Some(risk) = self.risk.as_mut() {
            if group_breach {
                risk.halt_with(
                    yixin_scope_risk::HaltSource::GroupBudget,
                    "组合预算超限，已停止开仓",
                );
            } else if risk.is_halted_by(yixin_scope_risk::HaltSource::GroupBudget) {
                risk.resume(yixin_scope_risk::HaltSource::GroupBudget);
            }
        }
        self.maybe_emergency_flatten(ts);
    }

    /// 按预算组成员合约聚合当前持仓的保证金与名义敞口。
    ///
    /// 成员匹配支持产品级前缀（`SHFE.rb` 命中 `rb2601`）；未配置成员或
    /// 无持仓的组不产生评估项（避免无意义的 0 敞口告警）。
    pub(super) fn group_exposures(
        &self,
        positions: &[yixin_core::Position],
    ) -> Vec<yixin_scope_risk::GroupExposure> {
        if self.config.groups.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(self.config.groups.len());
        for group in &self.config.groups {
            if group.name.trim().is_empty() || group.instruments.is_empty() {
                continue;
            }
            let (mut margin, mut notional) = (0.0f64, 0.0f64);
            for pos in positions {
                let symbol = pos.instrument.to_string();
                let member = group
                    .instruments
                    .iter()
                    .any(|m| symbol == *m || symbol.starts_with(m.as_str()));
                if !member {
                    continue;
                }
                let Some(spec) = self.specs.spec(&pos.instrument) else {
                    continue;
                };
                let price = self
                    .last_prices
                    .get(&pos.instrument)
                    .copied()
                    .unwrap_or_else(|| Price::from_f64(pos.avg_price, spec.tick_size));
                // Position.margin 不随盯市回写（账户层单独记账），组预算按规格实时计算。
                let underlying = spec.option.as_ref().and_then(|o| {
                    let uspec = self.specs.spec(&o.underlying)?;
                    self.last_prices
                        .get(&o.underlying)
                        .map(|p| p.to_f64(uspec.tick_size))
                });
                let m = spec.position_margin(
                    price,
                    Price::from_f64(pos.avg_price, spec.tick_size),
                    pos.qty(),
                    pos.side,
                    underlying,
                );
                margin += m.yuan().abs();
                let unit = match &spec.option {
                    Some(opt) => opt.strike_price * spec.multiplier as f64,
                    None => price.to_f64(spec.tick_size) * spec.multiplier as f64,
                };
                notional += unit * pos.qty() as f64;
            }
            out.push(yixin_scope_risk::GroupExposure {
                name: group.name.clone(),
                margin,
                notional,
                max_margin_pct: group.max_margin_pct,
                max_gross_leverage: group.max_gross_leverage,
            });
        }
        out
    }

    /// 可选自动减仓：命中配置的熔断来源时对全部持仓市价平仓（默认关闭）。
    ///
    /// 同一交易日只执行一次；已存在平仓委托的腿跳过，避免重复下单。
    pub(super) fn maybe_emergency_flatten(&mut self, ts: NaiveDateTime) {
        let (want_margin, want_daily, margin_hit, daily_hit) = {
            let Some(risk) = self.risk.as_ref() else {
                return;
            };
            let limits = risk.limits();
            (
                limits.emergency_flatten_on.iter().any(|s| s == "margin"),
                limits
                    .emergency_flatten_on
                    .iter()
                    .any(|s| s == "daily_loss"),
                risk.is_halted_by(yixin_scope_risk::HaltSource::Margin),
                risk.is_halted_by(yixin_scope_risk::HaltSource::DailyLoss),
            )
        };
        let trigger = (want_margin && margin_hit) || (want_daily && daily_hit);
        if !trigger {
            return;
        }
        let day = self
            .day
            .or_else(|| Some(self.config.calendar.trading_day_of(ts)));
        if self.emergency_flattened == day {
            return;
        }
        let positions = self.book.positions();
        if positions.is_empty() {
            self.emergency_flattened = day;
            return;
        }
        let mut count = 0usize;
        for pos in positions {
            if self.has_pending_close(&pos.instrument, pos.side) {
                continue;
            }
            if self
                .force_close(&pos.instrument, pos.side, pos.qty(), ts)
                .is_ok()
            {
                count += 1;
            }
        }
        self.emergency_flattened = day;
        if count > 0 {
            let source = if margin_hit {
                "保证金"
            } else {
                "日内亏损"
            };
            let message = format!("自动减仓已触发（{source}熔断）：市价平仓 {count} 个持仓");
            tracing::error!(%message, "自动减仓");
            self.last_reject = Some(message);
        }
    }
}
