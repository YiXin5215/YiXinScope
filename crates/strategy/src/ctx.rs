//! 策略上下文：引擎每个事件构造/更新，策略只读快照 + 下单 + 日志。
//!
//! 内部用 `Arc<Mutex<..>>`：引擎持有 `&mut StrategyCtx`，Rhai 宿主克隆句柄
//! 传给脚本，两者看到的是同一份状态。

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};

use chrono::{NaiveDate, NaiveDateTime};
use yixin_core::{
    Account, Bar, Direction, InstrumentId, Offset, OrderId, OrderRequest, OrderStatus, OrderType,
    Position, Price, SpecSource, Tick,
};

/// 单合约序列保留的最大 bar 数：策略的窗口类参数不能超到取不到样本。
pub const MAX_POINTS: usize = 5000;

/// 序列中的一根 bar（价格已换算为实际小数，仅用于策略计算）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SeriesPoint {
    pub dt: NaiveDateTime,
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    pub volume: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PositionView {
    pub instrument: InstrumentId,
    pub long: i64,
    pub short: i64,
    pub avg_price_long: f64,
    pub avg_price_short: f64,
}

impl PositionView {
    pub fn net(&self) -> i64 {
        self.long - self.short
    }

    /// 有持仓方向的均价；净持仓为零时返回 0。
    pub fn avg_price(&self) -> f64 {
        if self.long >= self.short && self.long > 0 {
            self.avg_price_long
        } else if self.short > 0 {
            self.avg_price_short
        } else {
            0.0
        }
    }
}

/// 策略可见的委托快照（引擎在每次回调前刷新，策略只读）。
///
/// 组合策略必须能区分「这一腿被拒了」和「这一腿还在路上」：把在途单当成拒单，
/// 会导致补腿/强平与新成交叠加，凭空造出一条反向裸腿。
#[derive(Debug, Clone, PartialEq)]
pub struct OrderView {
    pub id: OrderId,
    pub instrument: InstrumentId,
    pub direction: Direction,
    pub offset: Offset,
    /// 委托价（市价/条件单为 None），脚本可据此判断是否需要撤单重挂。
    pub price: Option<Price>,
    /// 委托总手数。
    pub qty: i64,
    /// 已成交手数。
    pub filled_qty: i64,
    pub status: OrderStatus,
}

impl OrderView {
    pub fn remaining(&self) -> i64 {
        (self.qty - self.filled_qty).max(0)
    }
}

struct Inner {
    now: NaiveDateTime,
    trading_day: NaiveDate,
    current: Option<InstrumentId>,
    series: HashMap<InstrumentId, VecDeque<SeriesPoint>>,
    max_points: usize,
    /// 本实例 K 线周期（分钟）。0 表示未知（日线等非日内数据），不做多周期聚合。
    base_minutes: i64,
    /// 多周期序列缓存：合约 → 周期分钟 → 聚合序列（随 `series` 同步推进）。
    aggs: HashMap<InstrumentId, HashMap<i64, VecDeque<SeriesPoint>>>,
    positions: HashMap<InstrumentId, PositionView>,
    account: Account,
    orders: Vec<OrderRequest>,
    /// 引擎刷新的活动委托快照。
    active_orders: Vec<OrderView>,
    /// 策略请求撤销的委托，引擎回调结束后取走。
    cancels: Vec<OrderId>,
    logs: Vec<String>,
    subscriptions: HashSet<InstrumentId>,
    params: HashMap<String, f64>,
    specs: Option<Arc<dyn SpecSource>>,
}

#[derive(Clone)]
pub struct StrategyCtx {
    inner: Arc<Mutex<Inner>>,
}

impl Default for StrategyCtx {
    fn default() -> Self {
        Self::new()
    }
}

impl StrategyCtx {
    pub fn new() -> Self {
        let epoch = NaiveDate::from_ymd_opt(1970, 1, 1)
            .unwrap()
            .and_hms_opt(0, 0, 0)
            .unwrap();
        StrategyCtx {
            inner: Arc::new(Mutex::new(Inner {
                now: epoch,
                trading_day: epoch.date(),
                current: None,
                series: HashMap::new(),
                max_points: MAX_POINTS,
                base_minutes: 0,
                aggs: HashMap::new(),
                positions: HashMap::new(),
                account: Account::new(yixin_core::Money::ZERO),
                orders: Vec::new(),
                active_orders: Vec::new(),
                cancels: Vec::new(),
                logs: Vec::new(),
                subscriptions: HashSet::new(),
                params: HashMap::new(),
                specs: None,
            })),
        }
    }

    /// 防中毒锁：某线程在持锁期间 panic 时，策略上下文继续可用，
    /// 避免一次 panic 把整个事件循环变成永久死锁。
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn with_specs(specs: Arc<dyn SpecSource>) -> Self {
        let ctx = Self::new();
        ctx.lock().specs = Some(specs);
        ctx
    }

    pub fn set_params(&self, params: HashMap<String, f64>) {
        self.lock().params = params;
    }

    pub fn param(&self, name: &str) -> f64 {
        self.lock().params.get(name).copied().unwrap_or(0.0)
    }

    pub fn params(&self) -> HashMap<String, f64> {
        self.lock().params.clone()
    }

    /// 引擎每个 bar 调用：更新时点、当前合约、序列、持仓、账户。
    pub fn begin_bar(&self, bar: &Bar, positions: &[Position], account: Account) {
        let tick = self.tick_size(&bar.instrument);
        let mut g = self.lock();
        g.now = bar.dt;
        g.trading_day = bar.trading_day;
        g.current = Some(bar.instrument.clone());
        g.account = account;
        Self::refresh_positions(&mut g, positions);
        let point = SeriesPoint {
            dt: bar.dt,
            open: bar.open.to_f64(tick),
            high: bar.high.to_f64(tick),
            low: bar.low.to_f64(tick),
            close: bar.close.to_f64(tick),
            volume: bar.volume,
        };
        let max = g.max_points;
        let series = g.series.entry(bar.instrument.clone()).or_default();
        series.push_back(point);
        while series.len() > max {
            series.pop_front();
        }
        // 已登记的多周期缓存同步推进：1m 触发、15m 过滤时无需每根重算整条序列。
        if let Some(by_minutes) = g.aggs.get_mut(&bar.instrument) {
            for (minutes, agg) in by_minutes.iter_mut() {
                Self::merge_point(agg, point, *minutes, max);
            }
        }
    }

    /// 登记本实例的 K 线周期（分钟）：多周期取数据此判断能否聚合。
    ///
    /// 引擎在创建/重载实例时调用一次；周期变化会清空聚合缓存，
    /// 避免新旧周期混在一份序列里。
    pub fn set_bar_period(&self, period: &str) {
        let minutes = yixin_core::timeframe::period_minutes(period).unwrap_or(0);
        let mut g = self.lock();
        if g.base_minutes != minutes {
            g.base_minutes = minutes;
            g.aggs.clear();
        }
    }

    /// 按 `period` 取最近 `n` 根序列（不足时返回已有部分，时间正序）。
    ///
    /// 周期小于等于实例周期时直接复用原始序列；更大的周期按
    /// [`yixin_core::timeframe::floor_to_minutes`] 分桶聚合，与离线
    /// `aggregate_bars` 同口径（首根开盘、末根收盘、极值高低、成交量累加）。
    /// 日线或非法周期返回空序列：手里的日内数据无法反推日线。
    pub fn period_series(&self, id: &InstrumentId, period: &str, n: usize) -> Vec<SeriesPoint> {
        let Some(minutes) = yixin_core::timeframe::period_minutes(period) else {
            return Vec::new();
        };
        let mut g = self.lock();
        let base = g.base_minutes;
        if base <= 0 {
            return Vec::new();
        }
        if minutes <= base {
            return g
                .series
                .get(id)
                .map(|s| s.iter().rev().take(n).rev().copied().collect())
                .unwrap_or_default();
        }
        if !g.aggs.get(id).is_some_and(|m| m.contains_key(&minutes)) {
            let max = g.max_points;
            let mut agg = VecDeque::new();
            if let Some(s) = g.series.get(id) {
                for p in s.iter().copied() {
                    Self::merge_point(&mut agg, p, minutes, max);
                }
            }
            g.aggs.entry(id.clone()).or_default().insert(minutes, agg);
        }
        g.aggs
            .get(id)
            .and_then(|m| m.get(&minutes))
            .map(|q| q.iter().rev().take(n).rev().copied().collect())
            .unwrap_or_default()
    }

    /// 把一根细周期序列点并入聚合序列：同桶内更新高低收与成交量，跨桶时新开一根。
    fn merge_point(agg: &mut VecDeque<SeriesPoint>, p: SeriesPoint, minutes: i64, max: usize) {
        let bucket = yixin_core::timeframe::floor_to_minutes(p.dt, minutes);
        if let Some(last) = agg.back_mut() {
            if last.dt == bucket {
                last.high = last.high.max(p.high);
                last.low = last.low.min(p.low);
                last.close = p.close;
                last.volume = last.volume.saturating_add(p.volume);
                return;
            }
        }
        agg.push_back(SeriesPoint { dt: bucket, ..p });
        while agg.len() > max {
            agg.pop_front();
        }
    }

    pub fn begin_tick(&self, tick: &Tick, positions: &[Position], account: Account) {
        let ts = self.tick_size(&tick.instrument);
        let mut g = self.lock();
        g.now = tick.dt;
        g.trading_day = tick.trading_day;
        g.current = Some(tick.instrument.clone());
        g.account = account;
        Self::refresh_positions(&mut g, positions);
        let _ = ts;
    }

    fn refresh_positions(g: &mut Inner, positions: &[Position]) {
        g.positions.clear();
        for p in positions {
            let view = g
                .positions
                .entry(p.instrument.clone())
                .or_insert_with(|| PositionView {
                    instrument: p.instrument.clone(),
                    long: 0,
                    short: 0,
                    avg_price_long: 0.0,
                    avg_price_short: 0.0,
                });
            match p.side {
                yixin_core::position::Side::Long => {
                    view.long = p.qty();
                    view.avg_price_long = p.avg_price;
                }
                yixin_core::position::Side::Short => {
                    view.short = p.qty();
                    view.avg_price_short = p.avg_price;
                }
            }
        }
    }

    pub fn tick_size(&self, id: &InstrumentId) -> f64 {
        let g = self.lock();
        g.specs.as_ref().map(|s| s.tick_size(id)).unwrap_or(1.0)
    }

    pub fn spec(&self, id: &InstrumentId) -> Option<yixin_core::InstrumentSpec> {
        let g = self.lock();
        g.specs.as_ref().and_then(|s| s.spec(id))
    }

    pub fn price_from_f64(&self, id: &InstrumentId, price: f64) -> Price {
        Price::from_f64(price, self.tick_size(id))
    }

    pub fn now(&self) -> NaiveDateTime {
        self.lock().now
    }

    pub fn trading_day(&self) -> NaiveDate {
        self.lock().trading_day
    }

    pub fn current_instrument(&self) -> Option<InstrumentId> {
        self.lock().current.clone()
    }

    pub fn account(&self) -> Account {
        self.lock().account
    }

    pub fn position(&self, id: &InstrumentId) -> PositionView {
        let g = self.lock();
        g.positions
            .get(id)
            .cloned()
            .unwrap_or_else(|| PositionView {
                instrument: id.clone(),
                long: 0,
                short: 0,
                avg_price_long: 0.0,
                avg_price_short: 0.0,
            })
    }

    pub fn positions(&self) -> Vec<PositionView> {
        self.lock().positions.values().cloned().collect()
    }

    /// 最近 `n` 根收盘价（实际价格），不足时返回已有部分。
    pub fn close_series(&self, id: &InstrumentId, n: usize) -> Vec<f64> {
        let g = self.lock();
        g.series
            .get(id)
            .map(|s| s.iter().rev().take(n).rev().map(|p| p.close).collect())
            .unwrap_or_default()
    }

    pub fn high_series(&self, id: &InstrumentId, n: usize) -> Vec<f64> {
        let g = self.lock();
        g.series
            .get(id)
            .map(|s| s.iter().rev().take(n).rev().map(|p| p.high).collect())
            .unwrap_or_default()
    }

    pub fn low_series(&self, id: &InstrumentId, n: usize) -> Vec<f64> {
        let g = self.lock();
        g.series
            .get(id)
            .map(|s| s.iter().rev().take(n).rev().map(|p| p.low).collect())
            .unwrap_or_default()
    }

    pub fn open_series(&self, id: &InstrumentId, n: usize) -> Vec<f64> {
        let g = self.lock();
        g.series
            .get(id)
            .map(|s| s.iter().rev().take(n).rev().map(|p| p.open).collect())
            .unwrap_or_default()
    }

    pub fn volume_series(&self, id: &InstrumentId, n: usize) -> Vec<f64> {
        let g = self.lock();
        g.series
            .get(id)
            .map(|s| {
                s.iter()
                    .rev()
                    .take(n)
                    .rev()
                    .map(|p| p.volume as f64)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// `offset` 从末尾倒数：0 = 当前 bar，1 = 上一根。
    pub fn bar_at(&self, id: &InstrumentId, offset: usize) -> Option<SeriesPoint> {
        let g = self.lock();
        let s = g.series.get(id)?;
        if offset >= s.len() {
            return None;
        }
        s.get(s.len() - 1 - offset).copied()
    }

    /// 最近 `n` 个序列点（含 `dt`），按时间正序返回；不足时返回已有部分。
    ///
    /// 双腿对齐需要 `dt`，逐根 `bar_at` 会按样本数加锁；跨品种策略请一次批量取。
    pub fn bar_series(&self, id: &InstrumentId, n: usize) -> Vec<SeriesPoint> {
        let g = self.lock();
        g.series
            .get(id)
            .map(|s| s.iter().rev().take(n).rev().copied().collect())
            .unwrap_or_default()
    }

    pub fn log(&self, msg: impl Into<String>) {
        self.lock().logs.push(msg.into());
    }

    pub fn subscribe(&self, id: InstrumentId) {
        self.lock().subscriptions.insert(id);
    }

    pub fn subscriptions(&self) -> Vec<InstrumentId> {
        self.lock().subscriptions.iter().cloned().collect()
    }

    pub fn push_order(&self, req: OrderRequest) {
        self.lock().orders.push(req);
    }

    /// 引擎取走本轮回调产生的订单。
    pub fn drain_orders(&self) -> Vec<OrderRequest> {
        std::mem::take(&mut self.lock().orders)
    }

    pub fn take_logs(&self) -> Vec<String> {
        std::mem::take(&mut self.lock().logs)
    }

    /* --------------------------- 委托可见性与撤单 --------------------------- */

    /// 引擎在每次策略回调前刷新活动委托快照。
    pub fn set_active_orders(&self, orders: Vec<OrderView>) {
        self.lock().active_orders = orders;
    }

    /// 当前所有活动委托（已报/挂单/部分成交）。
    pub fn active_orders(&self) -> Vec<OrderView> {
        self.lock().active_orders.clone()
    }

    /// 该合约是否有在途委托：组合补腿判定必须先排除它，否则「没成交」会被当成「被拒」。
    pub fn has_active_order(&self, id: &InstrumentId) -> bool {
        self.lock()
            .active_orders
            .iter()
            .any(|o| &o.instrument == id)
    }

    /// 同合约 + 同方向 + 同开平的在途委托是否存在（用于下单去重）。
    ///
    /// 同时覆盖「本根已入队、引擎尚未提交」的委托：一次回调里连续下两笔同向单
    /// 时，活动委托快照还没刷新，只看它会漏掉这一笔。
    pub fn has_active(&self, id: &InstrumentId, direction: Direction, offset: Offset) -> bool {
        let g = self.lock();
        let same =
            |i: &InstrumentId, d: Direction, o: Offset| i == id && d == direction && o == offset;
        g.active_orders
            .iter()
            .any(|o| same(&o.instrument, o.direction, o.offset))
            || g.orders
                .iter()
                .any(|r| same(&r.instrument, r.direction, r.offset))
    }

    /// 请求撤销一笔委托；引擎在回调结束后统一执行。
    ///
    /// 同一回调里重复撤同一笔只登记一次：脚本可能先按 id 撤、再 `cancel_all`，
    /// 重复请求会打到柜台并产生额外的撤单失败回报。
    pub fn cancel(&self, id: OrderId) {
        let mut g = self.lock();
        if !g.cancels.contains(&id) {
            g.cancels.push(id);
        }
    }

    /// 引擎取走本轮产生的撤单请求。
    pub fn drain_cancels(&self) -> Vec<OrderId> {
        std::mem::take(&mut self.lock().cancels)
    }

    pub fn buy(&self, id: &InstrumentId, qty: i64, order_type: OrderType, price: Option<Price>) {
        self.order(
            id,
            Direction::Buy,
            Offset::Open,
            qty,
            order_type,
            price,
            None,
        );
    }

    pub fn sell(&self, id: &InstrumentId, qty: i64, order_type: OrderType, price: Option<Price>) {
        self.order(
            id,
            Direction::Sell,
            Offset::Open,
            qty,
            order_type,
            price,
            None,
        );
    }

    /// 平多（卖出平仓）。
    pub fn close_long(
        &self,
        id: &InstrumentId,
        qty: i64,
        order_type: OrderType,
        price: Option<Price>,
    ) {
        self.order(
            id,
            Direction::Sell,
            Offset::Close,
            qty,
            order_type,
            price,
            None,
        );
    }

    /// 平空（买入平仓）。
    pub fn close_short(
        &self,
        id: &InstrumentId,
        qty: i64,
        order_type: OrderType,
        price: Option<Price>,
    ) {
        self.order(
            id,
            Direction::Buy,
            Offset::Close,
            qty,
            order_type,
            price,
            None,
        );
    }

    /* ------------------------- 条件单（止损/止损限价） ------------------------- */

    /// 买入止损单：最新价上穿 `stop_price` 后转市价买入（突破追多）。
    pub fn buy_stop(&self, id: &InstrumentId, qty: i64, stop_price: Price) {
        self.order(
            id,
            Direction::Buy,
            Offset::Open,
            qty,
            OrderType::Stop,
            None,
            Some(stop_price),
        );
    }

    /// 平多止损：最新价下穿 `stop_price` 后转市价卖出平仓。
    pub fn close_long_stop(&self, id: &InstrumentId, qty: i64, stop_price: Price) {
        self.order(
            id,
            Direction::Sell,
            Offset::Close,
            qty,
            OrderType::Stop,
            None,
            Some(stop_price),
        );
    }

    /// 多头移动止损（卖出平多）：触发价随市场新高抬升（极值 − 回撤距离）。
    ///
    /// `stop_price` 为初始触发价，`trailing_ticks` 为回撤距离（tick 数）；
    /// 价格创新高时触发价同步抬高，回撤到位即市价平仓。
    pub fn close_long_trailing_stop(
        &self,
        id: &InstrumentId,
        qty: i64,
        stop_price: Price,
        trailing_ticks: i64,
    ) {
        self.push_checked(
            OrderRequest::stop(id.clone(), Direction::Sell, Offset::Close, stop_price, qty)
                .with_trailing(trailing_ticks),
        );
    }

    /// 空头移动止损（买入平空）：触发价随市场新低下移（极值 + 回撤距离）。
    pub fn close_short_trailing_stop(
        &self,
        id: &InstrumentId,
        qty: i64,
        stop_price: Price,
        trailing_ticks: i64,
    ) {
        self.push_checked(
            OrderRequest::stop(id.clone(), Direction::Buy, Offset::Close, stop_price, qty)
                .with_trailing(trailing_ticks),
        );
    }

    /// 限价单 + GTD 有效期：到期仍未成交自动撤销（回测/模拟通道）。
    pub fn limit_gtd(
        &self,
        id: &InstrumentId,
        direction: Direction,
        offset: Offset,
        qty: i64,
        price: Price,
        expire: NaiveDateTime,
    ) {
        self.push_checked(
            OrderRequest::limit(id.clone(), direction, offset, price, qty).with_valid_until(expire),
        );
    }

    /// 冰山限价单：每批只暴露 `display_qty` 手，成交后以同价自动补挂下一批。
    ///
    /// 撮合与状态口径仍按整体订单：内部补挂不产生独立成交回调，
    /// 撤单 / GTD / 涨跌停封堵都作用于整张委托。
    pub fn limit_iceberg(
        &self,
        id: &InstrumentId,
        direction: Direction,
        offset: Offset,
        qty: i64,
        price: Price,
        display_qty: i64,
    ) {
        if display_qty <= 0 {
            self.log(format!("冰山单可见量非法: {display_qty}"));
            return;
        }
        self.push_checked(
            OrderRequest::limit(id.clone(), direction, offset, price, qty)
                .with_display_qty(display_qty as u64),
        );
    }

    /// 校验 + 在途去重后入队（条件单/带属性单的通用提交口）。
    fn push_checked(&self, req: OrderRequest) {
        // 在途去重：同一合约同方向同开平已有未结束委托时不再重复下单。
        // 移动止损/GTD 每根事件重挂会把队列塞满，与普通止损单同口径。
        if self.has_active(&req.instrument, req.direction, req.offset) {
            self.log(format!(
                "{} 已有同向在途委托（{:?}/{:?}），跳过重复下单",
                req.instrument, req.direction, req.offset
            ));
            return;
        }
        self.push_order(req);
    }

    /// 卖出止损限价单：触发后按 `price` 挂限价卖。
    pub fn sell_stop_limit(&self, id: &InstrumentId, qty: i64, stop_price: Price, price: Price) {
        self.order(
            id,
            Direction::Sell,
            Offset::Open,
            qty,
            OrderType::StopLimit,
            Some(price),
            Some(stop_price),
        );
    }

    /// 平空止损限价单：触发后按 `price` 挂限价买入平仓。
    pub fn close_short_stop_limit(
        &self,
        id: &InstrumentId,
        qty: i64,
        stop_price: Price,
        price: Price,
    ) {
        self.order(
            id,
            Direction::Buy,
            Offset::Close,
            qty,
            OrderType::StopLimit,
            Some(price),
            Some(stop_price),
        );
    }

    /// 通用提交：直接投递一份完整下单意图（FAK/FOK/组合标签等便捷方法覆盖不到的形态）。
    ///
    /// 校验规则与便捷方法一致：手数为正、需要限价的类型必须带价、
    /// 条件单必须带触发价；在途去重同样生效。
    pub fn submit(&self, req: OrderRequest) {
        if req.qty <= 0 {
            self.log(format!("下单手数非法: {}", req.qty));
            return;
        }
        if req.order_type.needs_limit_price() && req.price.is_none() {
            self.log("限价单缺少价格");
            return;
        }
        if req.order_type.is_conditional() && req.stop_price.is_none() {
            self.log("条件单缺少触发价");
            return;
        }
        if self.has_active(&req.instrument, req.direction, req.offset) {
            self.log(format!(
                "{} 已有同向在途委托（{:?}/{:?}），跳过重复下单",
                req.instrument, req.direction, req.offset
            ));
            return;
        }
        self.push_order(req);
    }

    fn order(
        &self,
        id: &InstrumentId,
        direction: Direction,
        offset: Offset,
        qty: i64,
        order_type: OrderType,
        price: Option<Price>,
        stop_price: Option<Price>,
    ) {
        if qty <= 0 {
            self.log(format!("下单手数非法: {qty}"));
            return;
        }
        if order_type.needs_limit_price() && price.is_none() {
            self.log("限价单缺少价格");
            return;
        }
        if order_type.is_conditional() && stop_price.is_none() {
            self.log("条件单缺少触发价");
            return;
        }
        // 在途去重：同一合约同方向同开平已有未结束委托时不再重复下单。
        // 缺了这一步，市价保护把单子挂成限价后，下一根会按「还没成交」再发一遍，
        // 两笔都成交就是双倍敞口。条件单（止损）同口径去重，
        // 避免策略每根 bar 重挂止损单把队列塞满。
        if self.has_active(id, direction, offset) {
            self.log(format!(
                "{id} 已有同向在途委托（{direction:?}/{offset:?}），跳过重复下单"
            ));
            return;
        }
        self.push_order(OrderRequest {
            instrument: id.clone(),
            direction,
            offset,
            price: if order_type == OrderType::Market {
                None
            } else {
                price
            },
            trailing_ticks: None,
            valid_until: None,
            qty,
            order_type,
            stop_price,
            combo: None,
            algo: None,
            display_qty: None,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yixin_core::Money;

    fn bar(px: f64) -> Bar {
        let d = NaiveDate::from_ymd_opt(2026, 11, 13).unwrap();
        let tick = Price::from_f64(px, 1.0);
        Bar::new(
            "SHFE.rb2601".parse().unwrap(),
            d,
            d.and_hms_opt(9, 1, 0).unwrap(),
            tick,
            tick,
            tick,
            tick,
            10,
            100,
        )
    }

    #[test]
    fn series_and_position_view() {
        let ctx = StrategyCtx::new();
        let id: InstrumentId = "SHFE.rb2601".parse().unwrap();
        for px in [3000.0, 3010.0, 3020.0] {
            ctx.begin_bar(&bar(px), &[], Account::new(Money::from_yuan(100_000.0)));
        }
        assert_eq!(ctx.close_series(&id, 2), vec![3010.0, 3020.0]);
        assert_eq!(ctx.bar_at(&id, 0).unwrap().close, 3020.0);
        assert_eq!(ctx.bar_at(&id, 1).unwrap().close, 3010.0);
        assert_eq!(
            ctx.trading_day(),
            NaiveDate::from_ymd_opt(2026, 11, 13).unwrap()
        );
    }

    #[test]
    fn period_series_aggregates_upward_and_reuses_base() {
        let ctx = StrategyCtx::new();
        // 实盘/回测启动时声明实例周期；未声明（0）时不做聚合。
        ctx.set_bar_period("1m");
        let id: InstrumentId = "SHFE.rb2601".parse().unwrap();
        let day = NaiveDate::from_ymd_opt(2026, 11, 13).unwrap();
        for (px, minute) in [(3000.0, 0u32), (3010.0, 5), (3020.0, 14), (3030.0, 15)] {
            let tick = Price::from_f64(px, 1.0);
            let bar = Bar::new(
                id.clone(),
                day,
                day.and_hms_opt(9, minute, 0).unwrap(),
                tick,
                tick,
                tick,
                tick,
                10,
                100,
            );
            ctx.begin_bar(&bar, &[], Account::new(Money::ZERO));
        }

        let agg = ctx.period_series(&id, "15m", 5);
        assert_eq!(agg.len(), 2, "09:00-09:14 一个桶，09:15 新开桶");
        assert_eq!(agg[0].dt, day.and_hms_opt(9, 0, 0).unwrap());
        assert_eq!(agg[0].open, 3000.0);
        assert_eq!(agg[0].high, 3020.0);
        assert_eq!(agg[0].low, 3000.0);
        assert_eq!(agg[0].close, 3020.0, "桶内外收盘价取末根");
        assert_eq!(agg[0].volume, 30, "桶内成交量累加");
        assert_eq!(agg[1].close, 3030.0);

        // 周期不高于实例周期：直接给原始序列，不重复聚合。
        assert_eq!(ctx.period_series(&id, "1m", 2).len(), 2);
        // 日线无法由日内数据反推。
        assert!(ctx.period_series(&id, "1d", 5).is_empty());
        assert!(ctx.period_series(&id, "bad", 5).is_empty());

        // 未声明周期的实例同样拒绝多周期取数。
        let raw = StrategyCtx::new();
        raw.begin_bar(&bar(3000.0), &[], Account::new(Money::ZERO));
        assert!(raw.period_series(&id, "15m", 5).is_empty());
    }

    #[test]
    fn bar_series_is_chronological_with_dt() {
        let ctx = StrategyCtx::new();
        let id: InstrumentId = "SHFE.rb2601".parse().unwrap();
        for px in [3000.0, 3010.0, 3020.0] {
            ctx.begin_bar(&bar(px), &[], Account::new(Money::ZERO));
        }
        // 正序返回，最后一个即当前 bar，与 bar_at(0) 一致。
        let s = ctx.bar_series(&id, 2);
        assert_eq!(s.len(), 2);
        assert_eq!(s[0].close, 3010.0);
        assert_eq!(s[1].close, 3020.0);
        // SeriesPoint 等值比较含 dt：末位与 bar_at(0) 相等即证明"正序 + 带时间戳"。
        assert_eq!(s.last(), ctx.bar_at(&id, 0).as_ref());
        // 超出序列长度时返回已有部分；未订阅合约返回空。
        assert_eq!(ctx.bar_series(&id, 99).len(), 3);
        assert!(
            ctx.bar_series(&"SHFE.hc2601".parse().unwrap(), 5)
                .is_empty()
        );
    }

    #[test]
    fn orders_are_queued_and_drained() {
        let ctx = StrategyCtx::new();
        let id: InstrumentId = "SHFE.rb2601".parse().unwrap();
        ctx.begin_bar(&bar(3000.0), &[], Account::new(Money::ZERO));
        ctx.buy(&id, 2, OrderType::Limit, Some(Price(2999)));
        ctx.close_short(&id, 1, OrderType::Market, None);
        let orders = ctx.drain_orders();
        assert_eq!(orders.len(), 2);
        assert_eq!(orders[0].qty, 2);
        assert_eq!(orders[1].offset, Offset::Close);
        assert!(ctx.drain_orders().is_empty());
    }

    #[test]
    fn duplicate_in_flight_order_is_skipped() {
        let ctx = StrategyCtx::new();
        let id: InstrumentId = "SHFE.rb2601".parse().unwrap();
        ctx.begin_bar(&bar(3000.0), &[], Account::new(Money::ZERO));
        assert!(ctx.drain_orders().is_empty());

        ctx.set_active_orders(vec![OrderView {
            id: 1,
            instrument: id.clone(),
            direction: Direction::Buy,
            offset: Offset::Open,
            price: None,
            qty: 1,
            filled_qty: 0,
            status: OrderStatus::Accepted,
        }]);
        ctx.buy(&id, 1, OrderType::Market, None);
        assert!(
            ctx.drain_orders().is_empty(),
            "已有同向在途委托时不应重复下单"
        );
        assert!(ctx.take_logs().iter().any(|l| l.contains("跳过重复下单")));

        // 反方向（平仓）不受同向去重影响。
        ctx.close_long(&id, 1, OrderType::Market, None);
        assert_eq!(ctx.drain_orders().len(), 1);
        assert!(ctx.has_active_order(&id));
    }

    #[test]
    fn trailing_stop_and_gtd_requests_are_queued() {
        let ctx = StrategyCtx::new();
        let id: InstrumentId = "SHFE.rb2601".parse().unwrap();
        ctx.begin_bar(&bar(3000.0), &[], Account::new(Money::ZERO));

        // 多头移动止损：Sell/Close 条件单 + 回撤距离
        ctx.close_long_trailing_stop(&id, 1, Price(2990), 10);
        // 限价 GTD：有效期挂在委托上
        let expire = NaiveDate::from_ymd_opt(2026, 11, 13)
            .unwrap()
            .and_hms_opt(14, 55, 0)
            .unwrap();
        ctx.limit_gtd(&id, Direction::Buy, Offset::Open, 2, Price(2999), expire);

        let orders = ctx.drain_orders();
        assert_eq!(orders.len(), 2);
        let trail = &orders[0];
        assert_eq!(trail.direction, Direction::Sell);
        assert_eq!(trail.offset, Offset::Close);
        assert_eq!(trail.order_type, OrderType::Stop);
        assert_eq!(trail.stop_price, Some(Price(2990)));
        assert_eq!(trail.trailing_ticks, Some(10));
        assert_eq!(trail.valid_until, None);
        let gtd = &orders[1];
        assert_eq!(gtd.order_type, OrderType::Limit);
        assert_eq!(gtd.price, Some(Price(2999)));
        assert_eq!(gtd.valid_until, Some(expire));
        assert_eq!(gtd.trailing_ticks, None);
    }

    #[test]
    fn trailing_stop_respects_in_flight_dedup() {
        let ctx = StrategyCtx::new();
        let id: InstrumentId = "SHFE.rb2601".parse().unwrap();
        ctx.begin_bar(&bar(3000.0), &[], Account::new(Money::ZERO));
        // 移动止损逐事件重挂：同向在途时必须去重，否则挂单队列被塞满
        ctx.set_active_orders(vec![OrderView {
            id: 1,
            instrument: id.clone(),
            direction: Direction::Sell,
            offset: Offset::Close,
            price: None,
            qty: 1,
            filled_qty: 0,
            status: OrderStatus::Accepted,
        }]);
        ctx.close_long_trailing_stop(&id, 1, Price(2990), 10);
        assert!(ctx.drain_orders().is_empty());
        assert!(ctx.take_logs().iter().any(|l| l.contains("跳过重复下单")));
    }

    #[test]
    fn cancel_requests_are_queued_for_engine() {
        let ctx = StrategyCtx::new();
        ctx.cancel(9);
        assert_eq!(ctx.drain_cancels(), vec![9]);
        assert!(ctx.drain_cancels().is_empty());
    }

    #[test]
    fn invalid_order_is_rejected_locally() {
        let ctx = StrategyCtx::new();
        let id: InstrumentId = "SHFE.rb2601".parse().unwrap();
        ctx.buy(&id, 0, OrderType::Market, None);
        ctx.buy(&id, 1, OrderType::Limit, None);
        assert!(ctx.drain_orders().is_empty());
        assert_eq!(ctx.take_logs().len(), 2);
    }

    #[test]
    fn stop_orders_carry_stop_price() {
        let ctx = StrategyCtx::new();
        let id: InstrumentId = "SHFE.rb2601".parse().unwrap();
        ctx.begin_bar(&bar(3000.0), &[], Account::new(Money::ZERO));
        ctx.buy_stop(&id, 1, Price(3010));
        ctx.close_long_stop(&id, 1, Price(2990));
        let orders = ctx.drain_orders();
        assert_eq!(orders.len(), 2);
        assert_eq!(orders[0].order_type, OrderType::Stop);
        assert_eq!(orders[0].direction, Direction::Buy);
        assert_eq!(orders[0].stop_price, Some(Price(3010)));
        assert_eq!(orders[0].price, None, "止损单触发后转市价，不携带限价");
        assert_eq!(orders[1].order_type, OrderType::Stop);
        assert_eq!(orders[1].offset, Offset::Close);
        assert_eq!(orders[1].stop_price, Some(Price(2990)));
    }

    #[test]
    fn stop_limit_orders_carry_both_prices() {
        let ctx = StrategyCtx::new();
        let id: InstrumentId = "SHFE.rb2601".parse().unwrap();
        ctx.begin_bar(&bar(3000.0), &[], Account::new(Money::ZERO));
        ctx.sell_stop_limit(&id, 2, Price(2980), Price(2975));
        ctx.close_short_stop_limit(&id, 1, Price(3020), Price(3025));
        let orders = ctx.drain_orders();
        assert_eq!(orders.len(), 2);
        assert_eq!(orders[0].order_type, OrderType::StopLimit);
        assert_eq!(orders[0].stop_price, Some(Price(2980)));
        assert_eq!(orders[0].price, Some(Price(2975)));
        assert_eq!(orders[1].direction, Direction::Buy);
        assert_eq!(orders[1].offset, Offset::Close);
    }

    #[test]
    fn duplicate_stop_order_is_skipped() {
        let ctx = StrategyCtx::new();
        let id: InstrumentId = "SHFE.rb2601".parse().unwrap();
        ctx.begin_bar(&bar(3000.0), &[], Account::new(Money::ZERO));
        ctx.close_long_stop(&id, 1, Price(2990));
        // 同一根回调里再挂一次同向止损：必须被去重，否则队列被止损单塞满。
        ctx.close_long_stop(&id, 1, Price(2985));
        let orders = ctx.drain_orders();
        assert_eq!(orders.len(), 1, "同向在途止损单应去重");
        assert_eq!(orders[0].stop_price, Some(Price(2990)));
        assert!(ctx.take_logs().iter().any(|l| l.contains("跳过重复下单")));
    }

    #[test]
    fn submit_validates_price_and_stop_requirements() {
        let ctx = StrategyCtx::new();
        let id: InstrumentId = "SHFE.rb2601".parse().unwrap();
        ctx.begin_bar(&bar(3000.0), &[], Account::new(Money::ZERO));
        // FAK 缺限价 → 拒绝；止损缺触发价 → 拒绝。
        ctx.submit(
            yixin_core::OrderRequest::fak(id.clone(), Direction::Buy, Offset::Open, Price(3000), 1)
                .with_price(None),
        );
        ctx.submit(yixin_core::OrderRequest {
            instrument: id.clone(),
            direction: Direction::Sell,
            offset: Offset::Close,
            price: None,
            stop_price: None,
            trailing_ticks: None,
            valid_until: None,
            qty: 1,
            order_type: OrderType::Stop,
            combo: None,
            algo: None,
            display_qty: None,
        });
        assert!(ctx.drain_orders().is_empty());
        assert!(ctx.take_logs().len() >= 2);
        // FOK 合法形态直接通过（便捷方法之外的形态走 submit）。
        ctx.submit(yixin_core::OrderRequest::fok(
            id,
            Direction::Buy,
            Offset::Open,
            Price(3000),
            1,
        ));
        let orders = ctx.drain_orders();
        assert_eq!(orders.len(), 1);
        assert_eq!(orders[0].order_type, OrderType::FOK);
    }

    /// 测试辅助：把已构造的 OrderRequest 价格清空（模拟缺价形态）。
    trait StripPrice {
        fn with_price(self, price: Option<Price>) -> Self;
    }
    impl StripPrice for yixin_core::OrderRequest {
        fn with_price(mut self, price: Option<Price>) -> Self {
            self.price = price;
            self
        }
    }
}
