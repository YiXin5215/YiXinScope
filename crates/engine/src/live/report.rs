//! `LiveEngine` 的snapshot、portfolio_greeks、cost_breakdown等职责簇。

use super::*;

impl LiveEngine {
    pub fn snapshot(&self) -> LiveSnapshot {
        let mut orders: Vec<Order> = self.orders.values().cloned().collect();
        orders.sort_by_key(|o| o.id);
        let now = self
            .now
            .unwrap_or_else(|| chrono::Local::now().naive_local());
        let risk_alerts: &[RiskAlert] = self.risk.as_ref().map(|r| r.count_alerts()).unwrap_or(&[]);
        LiveSnapshot {
            account: self.book.account(),
            positions: self.book.positions(),
            orders,
            last_prices: self.last_prices.clone(),
            halted: self.risk.as_ref().is_some_and(|r| r.is_halted()),
            halt_reason: self
                .risk
                .as_ref()
                .and_then(|r| r.halt_reason().map(str::to_string)),
            trading_day: self.day,
            trade_count: self.trade_count,
            day_pnl: self.book.day_pnl(),
            day_start_equity: self.book.day_start_equity(),
            trades: self.trade_log.clone(),
            last_reject: self.last_reject.clone(),
            alerts: merge_alerts(self.monitor.alerts(), risk_alerts),
            risk_stats: self.risk.as_ref().map(|r| r.stats(now)).unwrap_or_default(),
            equity_curve: self.equity_curve.clone(),
            costs: self.cost_breakdown(),
            position_stops: self.position_stop_views(),
            strategy_instances: self.strategy_instance_views(),
            algos: self.algo_views(),
            portfolio_greeks: self.portfolio_greeks(),
            bar_period: self.config.bar_period.as_str().to_string(),
        }
    }

    /// 组合希腊字母：逐期权持仓用最新价反推 IV，再按标的期货聚合。
    ///
    /// 缺最新价或无法定价的腿跳过并计数，不用成本价兜底。
    pub(super) fn portfolio_greeks(&self) -> Vec<PortfolioGreeks> {
        let today = self
            .now
            .map(|n| n.date())
            .unwrap_or_else(|| chrono::Local::now().date_naive());
        let mut out: BTreeMap<String, PortfolioGreeks> = BTreeMap::new();
        for pos in self.book.positions() {
            let Some(spec) = self.specs.spec(&pos.instrument) else {
                continue;
            };
            let Some(opt) = spec.option.as_ref() else {
                continue;
            };
            let key = opt.underlying.to_string();
            let entry = out.entry(key.clone()).or_insert_with(|| PortfolioGreeks {
                underlying: key,
                ..PortfolioGreeks::default()
            });
            let (Some(price), Some(expiry)) = (
                self.last_prices.get(&pos.instrument).copied(),
                opt.expiry_date,
            ) else {
                entry.skipped += 1;
                continue;
            };
            let Some(uspec) = self.specs.spec(&opt.underlying) else {
                entry.skipped += 1;
                continue;
            };
            let Some(ulast) = self.last_prices.get(&opt.underlying).copied() else {
                entry.skipped += 1;
                continue;
            };
            let t = years_to_expiry(expiry, today);
            let forward = ulast.to_f64(uspec.tick_size);
            let market = price.to_f64(spec.tick_size);
            let r = 0.02;
            // 反解失败回退固定 20%，并计入 skipped 供界面提示。
            let sigma = match implied_volatility(
                market,
                forward,
                opt.strike_price,
                t,
                r,
                opt.option_type,
            ) {
                Some(v) => v,
                None => {
                    entry.skipped += 1;
                    0.20
                }
            };
            let Some(g) = black76_greeks(forward, opt.strike_price, t, r, sigma, opt.option_type)
            else {
                entry.skipped += 1;
                continue;
            };
            let lots = pos.qty() as f64 * if pos.side == Side::Long { 1.0 } else { -1.0 };
            entry.delta_eq += g.delta * lots;
            entry.gamma += g.gamma * lots;
            entry.vega += g.vega * lots;
            entry.theta += g.theta * lots;
            entry.legs += 1;
        }
        out.into_values().collect()
    }

    /// 汇总成本归因（手续费/滑点/已实现 + 按品种拆分）。
    ///
    /// CTP 模式下本地累计会被柜台同步清零，因此以「柜台基准 + 同步后增量」
    /// 作为总量；模拟盘直接用本地累计。
    pub(super) fn cost_breakdown(&self) -> CostBreakdown {
        let mut by_product: Vec<ProductContribution> = self.attribution.values().cloned().collect();
        by_product.sort_by(|a, b| b.net().cents().cmp(&a.net().cents()));
        let (commission, realized) = match self.gateway_costs {
            Some((base_commission, base_realized)) => (
                base_commission + self.book.commission(),
                base_realized + self.book.realized(),
            ),
            None => (self.book.commission(), self.book.realized()),
        };
        CostBreakdown {
            commission,
            slippage: self.book.slippage(),
            realized,
            net: realized - commission,
            by_product,
        }
    }
}
