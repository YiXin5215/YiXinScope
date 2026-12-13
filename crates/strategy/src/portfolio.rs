//! 多品种组合层（阶段一：组合回测）。
//!
//! 单合约 [`crate::Strategy`] 每根 bar 只看到当前合约；组合策略需要在一个时点
//! 同时看到全品种的最新行情，并做跨品种的仓位与资金分配。
//!
//! 本模块提供：
//! - [`BarSnapshot`]：按合约索引的对齐快照；
//! - [`PortfolioCtx`]：包装单策略上下文，跨品种查询持仓/账户/序列；
//! - [`PortfolioStrategy`]：组合策略接口；
//! - [`PortfolioAdapter`]：把组合策略适配成普通 [`crate::Strategy`]，
//!   引擎无需改动即可跑组合回测。
//!
//! 对齐口径沿用「时间戳相等闸门」：默认只有全部订阅合约都在同一
//! 时间戳上有 bar 时才回调，缺腿可观测（不静默用新旧混合数据）。

use std::collections::{BTreeMap, HashMap};

use chrono::{NaiveDate, NaiveDateTime};
use yixin_core::{Bar, InstrumentId, OrderRequest, OrderType, OrderUpdate, Price, Trade};

use crate::ctx::{PositionView, StrategyCtx};
use crate::{Result, Strategy};

/// 组合层配置。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PortfolioConfig {
    /// true（默认）= 全部订阅合约在同一时间戳都有 bar 时才回调；
    /// false = 任一合约有新 bar 即回调，缺失腿沿用最后已知值。
    pub require_all: bool,
}

impl Default for PortfolioConfig {
    fn default() -> Self {
        PortfolioConfig { require_all: true }
    }
}

/// 某个时点的全品种快照（按合约代码排序，保证回调顺序确定）。
#[derive(Debug, Clone, Default)]
pub struct BarSnapshot {
    pub dt: NaiveDateTime,
    bars: BTreeMap<InstrumentId, Bar>,
}

impl BarSnapshot {
    pub fn new(dt: NaiveDateTime) -> Self {
        BarSnapshot {
            dt,
            bars: BTreeMap::new(),
        }
    }

    pub fn insert(&mut self, bar: Bar) {
        self.bars.insert(bar.instrument.clone(), bar);
    }

    pub fn bar(&self, id: &InstrumentId) -> Option<&Bar> {
        self.bars.get(id)
    }

    pub fn len(&self) -> usize {
        self.bars.len()
    }

    pub fn is_empty(&self) -> bool {
        self.bars.is_empty()
    }

    pub fn instruments(&self) -> impl Iterator<Item = &InstrumentId> {
        self.bars.keys()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&InstrumentId, &Bar)> {
        self.bars.iter()
    }
}

/// 组合策略上下文：跨品种查询 + 下单，底层复用单策略上下文。
pub struct PortfolioCtx<'a> {
    inner: &'a mut StrategyCtx,
}

impl<'a> PortfolioCtx<'a> {
    pub fn new(inner: &'a mut StrategyCtx) -> Self {
        PortfolioCtx { inner }
    }

    /// 只读底层上下文（需要本模块未包装的能力时使用）。
    pub fn inner(&self) -> &StrategyCtx {
        self.inner
    }

    /// 可变底层上下文：脚本宿主等需要在组合回调里维护自身状态
    /// （参数合并、初始化标记）的宿主实现使用。
    pub fn inner_mut(&mut self) -> &mut StrategyCtx {
        self.inner
    }

    pub fn subscribe(&self, id: InstrumentId) {
        self.inner.subscribe(id);
    }

    pub fn log(&self, msg: impl Into<String>) {
        self.inner.log(msg);
    }

    pub fn now(&self) -> NaiveDateTime {
        self.inner.now()
    }

    pub fn trading_day(&self) -> NaiveDate {
        self.inner.trading_day()
    }

    pub fn account(&self) -> yixin_core::Account {
        self.inner.account()
    }

    /// 全部持仓（跨品种）。
    pub fn positions(&self) -> Vec<PositionView> {
        self.inner.positions()
    }

    pub fn position(&self, id: &InstrumentId) -> PositionView {
        self.inner.position(id)
    }

    /// 跨品种净持仓（多 − 空）。
    pub fn net_position(&self, id: &InstrumentId) -> i64 {
        self.inner.position(id).net()
    }

    pub fn close_series(&self, id: &InstrumentId, n: usize) -> Vec<f64> {
        self.inner.close_series(id, n)
    }

    pub fn high_series(&self, id: &InstrumentId, n: usize) -> Vec<f64> {
        self.inner.high_series(id, n)
    }

    pub fn low_series(&self, id: &InstrumentId, n: usize) -> Vec<f64> {
        self.inner.low_series(id, n)
    }

    pub fn tick_size(&self, id: &InstrumentId) -> f64 {
        self.inner.tick_size(id)
    }

    pub fn spec(&self, id: &InstrumentId) -> Option<yixin_core::InstrumentSpec> {
        self.inner.spec(id)
    }

    pub fn buy(&self, id: &InstrumentId, qty: i64, order_type: OrderType, price: Option<Price>) {
        self.inner.buy(id, qty, order_type, price);
    }

    pub fn sell(&self, id: &InstrumentId, qty: i64, order_type: OrderType, price: Option<Price>) {
        self.inner.sell(id, qty, order_type, price);
    }

    pub fn close_long(
        &self,
        id: &InstrumentId,
        qty: i64,
        order_type: OrderType,
        price: Option<Price>,
    ) {
        self.inner.close_long(id, qty, order_type, price);
    }

    pub fn close_short(
        &self,
        id: &InstrumentId,
        qty: i64,
        order_type: OrderType,
        price: Option<Price>,
    ) {
        self.inner.close_short(id, qty, order_type, price);
    }

    /// 直接投递完整下单意图（FAK/FOK/冰山/组合标签等）。
    pub fn submit(&self, req: OrderRequest) {
        self.inner.submit(req);
    }
}

/// 组合策略接口。
pub trait PortfolioStrategy: Send {
    fn name(&self) -> &str;

    fn on_init(&mut self, ctx: &mut PortfolioCtx) -> Result<()>;

    /// 每个对齐时点收到全品种快照。
    fn on_bars(&mut self, ctx: &mut PortfolioCtx, snapshot: &BarSnapshot) -> Result<()>;

    fn on_stop(&mut self, _ctx: &mut PortfolioCtx) -> Result<()> {
        Ok(())
    }

    /// 委托状态变化；组合策略默认忽略，需要时按合约自行分发。
    fn on_order(&mut self, _ctx: &mut PortfolioCtx, _update: &OrderUpdate) -> Result<()> {
        Ok(())
    }

    /// 成交流水；组合策略默认忽略。
    fn on_trade(&mut self, _ctx: &mut PortfolioCtx, _trade: &Trade) -> Result<()> {
        Ok(())
    }

    fn params(&self) -> HashMap<String, f64> {
        HashMap::new()
    }
}

/// 把组合策略适配成普通策略：维护每个合约的最后已知 bar，
/// 在「全部订阅合约同一时间戳」时组装快照并回调。
pub struct PortfolioAdapter<T: PortfolioStrategy> {
    strategy: T,
    config: PortfolioConfig,
    subscribed: Vec<InstrumentId>,
    last: BTreeMap<InstrumentId, Bar>,
    last_emitted: Option<NaiveDateTime>,
    missing_logged: bool,
}

impl<T: PortfolioStrategy> PortfolioAdapter<T> {
    pub fn new(strategy: T) -> Self {
        Self::with_config(strategy, PortfolioConfig::default())
    }

    pub fn with_config(strategy: T, config: PortfolioConfig) -> Self {
        PortfolioAdapter {
            strategy,
            config,
            subscribed: Vec::new(),
            last: BTreeMap::new(),
            last_emitted: None,
            missing_logged: false,
        }
    }

    fn snapshot(&self, dt: NaiveDateTime) -> BarSnapshot {
        let mut snap = BarSnapshot::new(dt);
        for id in &self.subscribed {
            if let Some(bar) = self.last.get(id) {
                snap.insert(bar.clone());
            }
        }
        snap
    }
}

impl<T: PortfolioStrategy> Strategy for PortfolioAdapter<T> {
    fn name(&self) -> &str {
        self.strategy.name()
    }

    fn on_init(&mut self, ctx: &mut StrategyCtx) -> Result<()> {
        {
            let mut pctx = PortfolioCtx::new(ctx);
            self.strategy.on_init(&mut pctx)?;
        }
        // 订阅清单以组合策略自己声明的为准：引擎只按 bar 事件驱动，
        // 这里读取的是策略在 on_init 里 subscribe 的结果。
        self.subscribed = ctx.subscriptions();
        self.subscribed.sort_by_key(|i| i.to_string());
        Ok(())
    }

    fn on_bar(&mut self, ctx: &mut StrategyCtx, bar: &Bar) -> Result<()> {
        self.last.insert(bar.instrument.clone(), bar.clone());
        // 对齐闸门：默认要求全部订阅合约都已到达同一时间戳。
        let aligned = !self.config.require_all
            || self
                .subscribed
                .iter()
                .all(|id| self.last.get(id).is_some_and(|b| b.dt == bar.dt));
        if !aligned {
            return Ok(());
        }
        if self.last_emitted == Some(bar.dt) {
            return Ok(());
        }
        self.last_emitted = Some(bar.dt);
        let snapshot = self.snapshot(bar.dt);
        if snapshot.len() < self.subscribed.len() && !self.missing_logged {
            self.missing_logged = true;
            ctx.log(format!(
                "组合快照缺腿：订阅 {} 个合约，仅有 {} 个有行情（按配置沿用最后已知值）",
                self.subscribed.len(),
                snapshot.len()
            ));
        }
        let mut pctx = PortfolioCtx::new(ctx);
        self.strategy.on_bars(&mut pctx, &snapshot)
    }

    fn on_stop(&mut self, ctx: &mut StrategyCtx) -> Result<()> {
        let mut pctx = PortfolioCtx::new(ctx);
        self.strategy.on_stop(&mut pctx)
    }

    /// 组合层默认把委托回报转发给各腿脚本，脚本无需自己筛选合约。
    fn on_order(&mut self, ctx: &mut StrategyCtx, update: &OrderUpdate) -> Result<()> {
        let mut pctx = PortfolioCtx::new(ctx);
        self.strategy.on_order(&mut pctx, update)
    }

    fn on_trade(&mut self, ctx: &mut StrategyCtx, trade: &Trade) -> Result<()> {
        let mut pctx = PortfolioCtx::new(ctx);
        self.strategy.on_trade(&mut pctx, trade)
    }

    fn params(&self) -> HashMap<String, f64> {
        self.strategy.params()
    }
}

/// 便捷：直接把组合策略包装成引擎可用的 `Box<dyn Strategy>`。
pub fn boxed<T: PortfolioStrategy + 'static>(strategy: T) -> Box<dyn Strategy> {
    Box::new(PortfolioAdapter::new(strategy))
}

/// 便捷：带对齐配置的包装。
pub fn boxed_with<T: PortfolioStrategy + 'static>(
    strategy: T,
    config: PortfolioConfig,
) -> Box<dyn Strategy> {
    Box::new(PortfolioAdapter::with_config(strategy, config))
}

#[cfg(test)]
mod tests {
    use super::*;
    use yixin_core::Money;

    fn bar(id: &str, minute: u32, close: i64) -> Bar {
        let d = NaiveDate::from_ymd_opt(2026, 11, 13).unwrap();
        Bar::new(
            id.parse().unwrap(),
            d,
            d.and_hms_opt(9, minute, 0).unwrap(),
            Price(close),
            Price(close + 5),
            Price(close - 5),
            Price(close),
            100,
            1000,
        )
    }

    #[derive(Default)]
    struct Recorder {
        snaps: Vec<(NaiveDateTime, usize)>,
    }

    impl PortfolioStrategy for Recorder {
        fn name(&self) -> &str {
            "recorder"
        }
        fn on_init(&mut self, ctx: &mut PortfolioCtx) -> Result<()> {
            ctx.subscribe("SHFE.rb".parse().unwrap());
            ctx.subscribe("SHFE.hc".parse().unwrap());
            Ok(())
        }
        fn on_bars(&mut self, _ctx: &mut PortfolioCtx, snapshot: &BarSnapshot) -> Result<()> {
            self.snaps.push((snapshot.dt, snapshot.len()));
            Ok(())
        }
    }

    #[test]
    fn snapshot_emits_once_per_aligned_timestamp() {
        let mut adapter = PortfolioAdapter::new(Recorder::default());
        let mut ctx = StrategyCtx::new();
        adapter.on_init(&mut ctx).unwrap();
        let rb: InstrumentId = "SHFE.rb".parse().unwrap();
        let hc: InstrumentId = "SHFE.hc".parse().unwrap();
        let account = yixin_core::Account::new(Money::from_yuan(1_000_000.0));
        // rb 先到（缺 hc）不发；hc 同刻到达才发一次。
        ctx.begin_bar(&bar("SHFE.rb", 1, 3000), &[], account);
        adapter.on_bar(&mut ctx, &bar("SHFE.rb", 1, 3000)).unwrap();
        assert!(adapter.strategy.snaps.is_empty(), "缺腿时不应对齐");
        ctx.begin_bar(&bar("SHFE.hc", 1, 3000), &[], account);
        adapter.on_bar(&mut ctx, &bar("SHFE.hc", 1, 3000)).unwrap();
        assert_eq!(adapter.strategy.snaps.len(), 1);
        assert_eq!(adapter.strategy.snaps[0].1, 2);
        // 同一时刻的重复事件不再重复回调。
        adapter.on_bar(&mut ctx, &bar("SHFE.hc", 1, 3001)).unwrap();
        assert_eq!(adapter.strategy.snaps.len(), 1);
        let _ = (rb, hc);
    }

    #[test]
    fn require_all_false_uses_last_known_bar() {
        let mut adapter = PortfolioAdapter::with_config(
            Recorder::default(),
            PortfolioConfig { require_all: false },
        );
        let mut ctx = StrategyCtx::new();
        adapter.on_init(&mut ctx).unwrap();
        let account = yixin_core::Account::new(Money::from_yuan(1_000_000.0));
        ctx.begin_bar(&bar("SHFE.rb", 1, 3000), &[], account);
        adapter.on_bar(&mut ctx, &bar("SHFE.rb", 1, 3000)).unwrap();
        // 只有 rb 有行情时也回调，快照里只有 rb 一根。
        assert_eq!(adapter.strategy.snaps.len(), 1);
        assert_eq!(adapter.strategy.snaps[0].1, 1);
    }
}
