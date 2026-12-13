//! 撮合器：只有「上一根 bar 的挂单」参与当前 bar 撮合，杜绝未来函数。
//!
//! 规则：
//! - 市价单：以下一根开盘价 ± 滑点成交；开盘涨/跌停时对应方向不成交；
//! - 限价买：开盘价低于限价则按开盘价成交（价格改善），否则最低价触及限价按限价成交；
//! - 限价卖：开盘价高于限价则按开盘价成交，否则最高价触及限价按限价成交；
//! - 成交价被涨跌停价钳制（不可能成交在板外）。

use chrono::{NaiveDate, NaiveDateTime};
use yixin_core::{Bar, Direction, InstrumentSpec, OrderId, OrderRequest, OrderType, Price, Tick};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingOrder {
    pub id: OrderId,
    pub request: OrderRequest,
    pub created_at: NaiveDateTime,
    pub created_trading_day: NaiveDate,
    /// 移动止损已跟踪的市场极值（多头记最高价、空头记最低价）；
    /// 非 trailing 单为空。由撮合循环在判定触发前维护。
    pub trail_extreme: Option<Price>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MatchOutcome {
    /// 成交价与成交量。
    Filled { price: Price, qty: i64 },
    /// 未触及，继续挂单。
    Pending,
    /// 因涨跌停等原因当日无法成交（继续挂单，但不消耗）。
    Blocked,
    /// 数据异常（合约不匹配等），直接撤单。
    Rejected(String),
    /// 本次撮合后委托终结为已撤（FOK 无法全部成交 / FAK 无成交）。
    Killed(String),
}

/// 判断订单在当前 bar 是否成交（全额成交口径）。
pub fn try_match(
    order: &PendingOrder,
    bar: &Bar,
    spec: &InstrumentSpec,
    slippage_ticks: i64,
) -> MatchOutcome {
    try_match_with(order, bar, spec, slippage_ticks, 0.0)
}

/// 带成交量参与率的撮合。
///
/// `participation <= 0` 表示不限制（全部成交），与旧行为一致；
/// 正数表示单根 bar 最多吃掉该 bar 成交量的这个比例，剩余手数留到后续 bar。
/// 多合约流动性不同，全额成交假设会把回测收益系统性抬高。
pub fn try_match_with(
    order: &PendingOrder,
    bar: &Bar,
    spec: &InstrumentSpec,
    slippage_ticks: i64,
    participation: f64,
) -> MatchOutcome {
    if order.request.instrument != bar.instrument {
        return MatchOutcome::Rejected(format!(
            "订单合约 {} 与行情 {} 不一致",
            order.request.instrument, bar.instrument
        ));
    }
    let mut qty = order.request.qty;
    if qty <= 0 {
        return MatchOutcome::Rejected("手数非法".into());
    }
    // 同一根 bar 内先产生再撮合 = 未来函数；上方调用保证，这里再兜底一次。
    if order.created_at >= bar.dt {
        return MatchOutcome::Pending;
    }
    if participation > 0.0 {
        if bar.volume <= 0 {
            return MatchOutcome::Pending;
        }
        let cap = (bar.volume as f64 * participation).floor() as i64;
        if cap <= 0 {
            return MatchOutcome::Pending;
        }
        qty = qty.min(cap);
    }

    let req = &order.request;
    // 条件单：未触发的挂单保持等待；触发后按市价/限价撮合。
    let stop = match req.order_type {
        OrderType::Stop | OrderType::StopLimit => {
            let Some(stop) = req.stop_price else {
                return MatchOutcome::Rejected("条件单缺少触发价".into());
            };
            let hit = match req.direction {
                Direction::Buy => bar.high.ticks() >= stop.ticks(),
                Direction::Sell => bar.low.ticks() <= stop.ticks(),
            };
            if !hit {
                return MatchOutcome::Pending;
            }
            Some(stop)
        }
        _ => None,
    };
    let slip = slippage_ticks.max(0);
    let mut fill = match (req.order_type, req.direction, req.price) {
        (OrderType::Market, Direction::Buy, _) => {
            if bar.opens_limit_up() {
                return MatchOutcome::Blocked;
            }
            bar.open.ticks() + slip
        }
        (OrderType::Market, Direction::Sell, _) => {
            if bar.opens_limit_down() {
                return MatchOutcome::Blocked;
            }
            bar.open.ticks() - slip
        }
        // 条件单触发后转市价：跳空时按「开盘价与触发价中较差的一方」成交，
        // 不假设拿到触发价本身（回测宁保守勿乐观）。
        (OrderType::Stop, Direction::Buy, _) => {
            if bar.opens_limit_up() {
                return MatchOutcome::Blocked;
            }
            bar.open.ticks().max(stop.map_or(0, |s| s.ticks())) + slip
        }
        (OrderType::Stop, Direction::Sell, _) => {
            if bar.opens_limit_down() {
                return MatchOutcome::Blocked;
            }
            bar.open.ticks().min(stop.map_or(i64::MAX, |s| s.ticks())) - slip
        }
        (typ, Direction::Buy, Some(limit)) => {
            if bar.opens_limit_up() {
                return MatchOutcome::Blocked;
            }
            if bar.open <= limit {
                bar.open.ticks()
            } else if bar.low <= limit {
                limit.ticks()
            } else {
                return ioc_or_pending(typ, "FAK 未成交", "FOK 未成交");
            }
        }
        (typ, Direction::Sell, Some(limit)) => {
            if bar.opens_limit_down() {
                return MatchOutcome::Blocked;
            }
            if bar.open >= limit {
                bar.open.ticks()
            } else if bar.high >= limit {
                limit.ticks()
            } else {
                return ioc_or_pending(typ, "FAK 未成交", "FOK 未成交");
            }
        }
        (OrderType::StopLimit, _, None) | (OrderType::FAK, _, None) | (OrderType::FOK, _, None) => {
            return MatchOutcome::Rejected("限价单缺少价格".into());
        }
        (OrderType::Limit, _, None) => {
            return MatchOutcome::Rejected("限价单缺少价格".into());
        }
    };

    // FOK 要求全部成交；成交量不足（含成交量参与率限制）则整单撤销。
    if req.order_type == OrderType::FOK && qty < order.request.qty {
        return MatchOutcome::Killed("FOK 无法全部成交".into());
    }

    // 成交价必须落在 bar 的价格区间内，并被涨跌停钳制。
    let low = bar.low.ticks();
    let high = bar.high.ticks();
    fill = fill.clamp(low, high);
    if let Some(up) = bar.limit_up {
        fill = fill.min(up.ticks());
    }
    if let Some(dn) = bar.limit_down {
        fill = fill.max(dn.ticks());
    }

    // 让编译器明确 spec 被使用（费率由账本计算，此处只做合约校验）。
    let _ = spec.tick_size;
    MatchOutcome::Filled {
        price: Price(fill),
        qty,
    }
}

/// tick 级撮合：以最新价为唯一价格样本。
///
/// 与 bar 级规则对齐，但单 tick 没有 bar 内的高低区间：
/// - 市价单 = 最新价 ± 滑点；
/// - 限价买：最新价 ≤ 限价即成交（价格改善到最新价），否则挂单/终结；
/// - 条件单：最新价触及触发价后按市价/限价撮合，触发价与成交价同 tick 保守取较差者；
/// - 涨跌停：tick 自带涨跌停价且最新价触及停板时，对应方向不成交；
/// - `tick_volume` 是该 tick 的成交增量（非累计口径），`participation > 0` 时
///   以它封顶：本 tick 无成交（增量 ≤ 0）就继续等待。
pub fn try_match_tick(
    order: &PendingOrder,
    tick: &Tick,
    tick_volume: i64,
    slippage_ticks: i64,
    participation: f64,
) -> MatchOutcome {
    if order.request.instrument != tick.instrument {
        return MatchOutcome::Rejected(format!(
            "订单合约 {} 与行情 {} 不一致",
            order.request.instrument, tick.instrument
        ));
    }
    let mut qty = order.request.qty;
    if qty <= 0 {
        return MatchOutcome::Rejected("手数非法".into());
    }
    // 同一 tick 内先产生再撮合 = 未来函数；上层调用保证，这里再兜底一次。
    if order.created_at >= tick.dt {
        return MatchOutcome::Pending;
    }
    if participation > 0.0 {
        if tick_volume <= 0 {
            return MatchOutcome::Pending;
        }
        qty = qty.min(tick_volume);
    }

    let req = &order.request;
    // 条件单：未触发的挂单保持等待；触发后按市价/限价撮合。
    let stop = match req.order_type {
        OrderType::Stop | OrderType::StopLimit => {
            let Some(stop) = req.stop_price else {
                return MatchOutcome::Rejected("条件单缺少触发价".into());
            };
            let hit = match req.direction {
                Direction::Buy => tick.last.ticks() >= stop.ticks(),
                Direction::Sell => tick.last.ticks() <= stop.ticks(),
            };
            if !hit {
                return MatchOutcome::Pending;
            }
            Some(stop)
        }
        _ => None,
    };
    // 涨跌停：最新价已触及停板价的方向无法成交（tick 未带涨跌停价时不启用）。
    let limit_up = tick.limit_up.map(|p| p.ticks());
    let limit_down = tick.limit_down.map(|p| p.ticks());
    let blocked_for_buy = limit_up.is_some_and(|up| tick.last.ticks() >= up);
    let blocked_for_sell = limit_down.is_some_and(|dn| tick.last.ticks() <= dn);
    let slip = slippage_ticks.max(0);
    let mut fill = match (req.order_type, req.direction, req.price) {
        (OrderType::Market, Direction::Buy, _) => {
            if blocked_for_buy {
                return MatchOutcome::Blocked;
            }
            tick.last.ticks() + slip
        }
        (OrderType::Market, Direction::Sell, _) => {
            if blocked_for_sell {
                return MatchOutcome::Blocked;
            }
            tick.last.ticks() - slip
        }
        // 条件单触发后转市价：触发与成交在同一 tick，保守按
        // 「最新价与触发价中较差的一方」成交，不假设拿到触发价本身。
        (OrderType::Stop, Direction::Buy, _) => {
            if blocked_for_buy {
                return MatchOutcome::Blocked;
            }
            tick.last.ticks().max(stop.map_or(0, |s| s.ticks())) + slip
        }
        (OrderType::Stop, Direction::Sell, _) => {
            if blocked_for_sell {
                return MatchOutcome::Blocked;
            }
            tick.last.ticks().min(stop.map_or(i64::MAX, |s| s.ticks())) - slip
        }
        (typ, Direction::Buy, Some(limit)) => {
            if blocked_for_buy {
                return MatchOutcome::Blocked;
            }
            if tick.last <= limit {
                tick.last.ticks()
            } else {
                return ioc_or_pending(typ, "FAK 未成交", "FOK 未成交");
            }
        }
        (typ, Direction::Sell, Some(limit)) => {
            if blocked_for_sell {
                return MatchOutcome::Blocked;
            }
            if tick.last >= limit {
                tick.last.ticks()
            } else {
                return ioc_or_pending(typ, "FAK 未成交", "FOK 未成交");
            }
        }
        (OrderType::StopLimit, _, None) | (OrderType::FAK, _, None) | (OrderType::FOK, _, None) => {
            return MatchOutcome::Rejected("限价单缺少价格".into());
        }
        (OrderType::Limit, _, None) => {
            return MatchOutcome::Rejected("限价单缺少价格".into());
        }
    };

    // FOK 要求全部成交；成交量不足（含参与率限制）则整单撤销。
    if req.order_type == OrderType::FOK && qty < order.request.qty {
        return MatchOutcome::Killed("FOK 无法全部成交".into());
    }

    // 滑点是成交模型的一部分（成交价可以偏离 last），但不可能越过涨跌停板。
    // 注意 tick.high/low 是「日内最高/最低」，不是本 tick 的成交区间，不能用来钳制。
    if let Some(up) = limit_up {
        fill = fill.min(up);
    }
    if let Some(dn) = limit_down {
        fill = fill.max(dn);
    }
    MatchOutcome::Filled {
        price: Price(fill),
        qty,
    }
}

/// 即时单（FAK/FOK）价格不可成交时直接终结，其余类型继续挂单。
fn ioc_or_pending(typ: OrderType, fak_msg: &str, fok_msg: &str) -> MatchOutcome {
    match typ {
        OrderType::FAK => MatchOutcome::Killed(fak_msg.to_string()),
        OrderType::FOK => MatchOutcome::Killed(fok_msg.to_string()),
        _ => MatchOutcome::Pending,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDateTime;
    use yixin_core::InstrumentId;

    fn dt(min: u32) -> NaiveDateTime {
        NaiveDate::from_ymd_opt(2026, 11, 13)
            .unwrap()
            .and_hms_opt(9, min, 0)
            .unwrap()
    }

    fn bar(o: i64, h: i64, l: i64, c: i64) -> Bar {
        Bar::new(
            "SHFE.rb".parse().unwrap(),
            NaiveDate::from_ymd_opt(2026, 11, 13).unwrap(),
            dt(1),
            Price(o),
            Price(h),
            Price(l),
            Price(c),
            100,
            1000,
        )
    }

    fn spec() -> InstrumentSpec {
        use yixin_core::CommissionRate;
        InstrumentSpec {
            id: "SHFE.rb".parse().unwrap(),
            name: "rb".into(),
            tick_size: 1.0,
            multiplier: 10,
            margin_rate: 0.1,
            commission_open: CommissionRate::Ratio(0.0001),
            commission_close: CommissionRate::Ratio(0.0001),
            commission_close_today: None,
            session: vec![],
            price_limit_pct: 0.07,
            option: None,
        }
    }

    fn order(
        direction: Direction,
        order_type: OrderType,
        price: Option<Price>,
        created: NaiveDateTime,
    ) -> PendingOrder {
        PendingOrder {
            id: 1,
            request: OrderRequest {
                instrument: "SHFE.rb".parse().unwrap(),
                direction,
                offset: yixin_core::Offset::Open,
                price,
                stop_price: None,
                trailing_ticks: None,
                valid_until: None,
                qty: 2,
                order_type,
                combo: None,
                algo: None,
                display_qty: None,
            },
            trail_extreme: None,
            created_at: created,
            created_trading_day: created.date(),
        }
    }

    #[test]
    fn market_buy_fills_at_open_with_slippage() {
        let o = order(Direction::Buy, OrderType::Market, None, dt(0));
        let m = try_match(&o, &bar(3000, 3020, 2990, 3010), &spec(), 1);
        assert_eq!(
            m,
            MatchOutcome::Filled {
                price: Price(3001),
                qty: 2
            }
        );
    }

    #[test]
    fn market_sell_fills_at_open_minus_slippage() {
        let o = order(Direction::Sell, OrderType::Market, None, dt(0));
        let m = try_match(&o, &bar(3000, 3020, 2990, 3010), &spec(), 2);
        assert_eq!(
            m,
            MatchOutcome::Filled {
                price: Price(2998),
                qty: 2
            }
        );
    }

    #[test]
    fn limit_buy_gets_price_improvement() {
        let o = order(Direction::Buy, OrderType::Limit, Some(Price(3005)), dt(0));
        let m = try_match(&o, &bar(3000, 3020, 2990, 3010), &spec(), 1);
        assert_eq!(
            m,
            MatchOutcome::Filled {
                price: Price(3000),
                qty: 2
            }
        );
    }

    #[test]
    fn limit_buy_waits_when_not_touched() {
        let o = order(Direction::Buy, OrderType::Limit, Some(Price(2980)), dt(0));
        let m = try_match(&o, &bar(3000, 3020, 2990, 3010), &spec(), 1);
        assert_eq!(m, MatchOutcome::Pending);
    }

    #[test]
    fn limit_sell_fills_at_limit_when_high_crosses() {
        let o = order(Direction::Sell, OrderType::Limit, Some(Price(3010)), dt(0));
        let m = try_match(&o, &bar(3000, 3015, 2990, 3005), &spec(), 1);
        assert_eq!(
            m,
            MatchOutcome::Filled {
                price: Price(3010),
                qty: 2
            }
        );
    }

    #[test]
    fn same_bar_order_cannot_fill() {
        let o = order(Direction::Buy, OrderType::Market, None, dt(1));
        let m = try_match(&o, &bar(3000, 3020, 2990, 3010), &spec(), 1);
        assert_eq!(m, MatchOutcome::Pending);
    }

    #[test]
    fn limit_up_blocks_market_buy() {
        let o = order(Direction::Buy, OrderType::Market, None, dt(0));
        let mut b = bar(3000, 3000, 3000, 3000);
        b.limit_up = Some(Price(3000));
        assert_eq!(try_match(&o, &b, &spec(), 1), MatchOutcome::Blocked);
    }

    #[test]
    fn mismatched_instrument_is_rejected() {
        let mut o = order(Direction::Buy, OrderType::Market, None, dt(0));
        o.request.instrument = "DCE.m".parse().unwrap();
        assert!(matches!(
            try_match(&o, &bar(3000, 3020, 2990, 3010), &spec(), 1),
            MatchOutcome::Rejected(_)
        ));
    }

    #[test]
    fn instrument_id_type_is_used() {
        let id: InstrumentId = "SHFE.rb".parse().unwrap();
        assert_eq!(id.to_string(), "SHFE.rb");
    }

    fn pending(req: OrderRequest) -> PendingOrder {
        PendingOrder {
            id: 9,
            request: req,
            created_at: dt(0),
            created_trading_day: dt(0).date(),
            trail_extreme: None,
        }
    }

    #[test]
    fn stop_buy_triggers_at_worse_of_open_and_stop() {
        let req = OrderRequest::stop(
            "SHFE.rb".parse().unwrap(),
            Direction::Buy,
            yixin_core::Offset::Open,
            Price(3010),
            1,
        );
        // high 3020 触及 3010：按 max(open 3000, 3010)+1 滑点成交。
        let m = try_match(&pending(req), &bar(3000, 3020, 2990, 3010), &spec(), 1);
        assert_eq!(
            m,
            MatchOutcome::Filled {
                price: Price(3011),
                qty: 1
            }
        );
    }

    #[test]
    fn stop_not_touched_stays_pending() {
        let req = OrderRequest::stop(
            "SHFE.rb".parse().unwrap(),
            Direction::Sell,
            yixin_core::Offset::Open,
            Price(2950),
            1,
        );
        let m = try_match(&pending(req), &bar(3000, 3020, 2990, 3010), &spec(), 1);
        assert_eq!(m, MatchOutcome::Pending);
    }

    #[test]
    fn fok_without_enough_volume_is_killed() {
        let req = OrderRequest::fok(
            "SHFE.rb".parse().unwrap(),
            Direction::Buy,
            yixin_core::Offset::Open,
            Price(3010),
            100,
        );
        // bar 成交量 100、参与率 50% ⇒ 只能成交 50 手，FOK 全员撤单。
        let m = try_match_with(&pending(req), &bar(3000, 3020, 2990, 3010), &spec(), 0, 0.5);
        assert_eq!(m, MatchOutcome::Killed("FOK 无法全部成交".into()));
    }

    #[test]
    fn fak_not_touched_is_killed_not_pending() {
        let req = OrderRequest::fak(
            "SHFE.rb".parse().unwrap(),
            Direction::Buy,
            yixin_core::Offset::Open,
            Price(2980),
            1,
        );
        let m = try_match(&pending(req), &bar(3000, 3020, 2990, 3010), &spec(), 1);
        assert_eq!(m, MatchOutcome::Killed("FAK 未成交".into()));
    }

    /* ------------------------- tick 级撮合 ------------------------- */

    fn tick(last: i64, cum_volume: i64) -> Tick {
        Tick {
            instrument: "SHFE.rb".parse().unwrap(),
            trading_day: NaiveDate::from_ymd_opt(2026, 11, 13).unwrap(),
            dt: NaiveDate::from_ymd_opt(2026, 11, 13)
                .unwrap()
                .and_hms_opt(9, 0, 30)
                .unwrap(),
            last: Price(last),
            open: Price(3000),
            high: Price(last.max(3000)),
            low: Price(last.min(3000)),
            pre_close: Price(3000),
            volume: cum_volume,
            open_interest: 1000,
            bid1: None,
            ask1: None,
            limit_up: None,
            limit_down: None,
            bids: vec![],
            asks: vec![],
        }
    }

    #[test]
    fn tick_market_buy_fills_at_last_plus_slip() {
        let o = order(Direction::Buy, OrderType::Market, None, dt(0));
        let t = tick(3012, 50);
        let m = try_match_tick(&o, &t, 10, 1, 0.0);
        assert_eq!(
            m,
            MatchOutcome::Filled {
                price: Price(3013),
                qty: 2
            }
        );
    }

    #[test]
    fn tick_same_tick_order_cannot_fill() {
        // 与行情同一时刻产生的订单必须等下一 tick，杜绝未来函数。
        let o = order(Direction::Buy, OrderType::Market, None, t_dt());
        let m = try_match_tick(&o, &tick(3010, 50), 10, 0, 0.0);
        assert_eq!(m, MatchOutcome::Pending);
    }

    #[test]
    fn tick_limit_buy_fills_at_last_when_crossed() {
        // 最新价 2990 ≤ 限价 2995：按最新价成交（价格改善）。
        let o = order(Direction::Buy, OrderType::Limit, Some(Price(2995)), dt(0));
        let m = try_match_tick(&o, &tick(2990, 50), 0, 0, 0.0);
        assert_eq!(
            m,
            MatchOutcome::Filled {
                price: Price(2990),
                qty: 2
            }
        );
        // 最新价高于限价：限价买不成交，继续挂单。
        let m2 = try_match_tick(&o, &tick(3000, 50), 0, 0, 0.0);
        assert_eq!(m2, MatchOutcome::Pending);
    }

    #[test]
    fn tick_stop_triggers_conservatively() {
        let make = || {
            OrderRequest::stop(
                "SHFE.rb".parse().unwrap(),
                Direction::Buy,
                yixin_core::Offset::Open,
                Price(3005),
                2,
            )
        };
        // 最新价 3008 已上穿 3005：保守按 max(3008, 3005)+1 成交。
        let m = try_match_tick(&pending(make()), &tick(3008, 50), 0, 1, 0.0);
        assert_eq!(
            m,
            MatchOutcome::Filled {
                price: Price(3009),
                qty: 2
            }
        );
        // 未触及：继续等待。
        let m2 = try_match_tick(&pending(make()), &tick(3000, 50), 0, 1, 0.0);
        assert_eq!(m2, MatchOutcome::Pending);
    }

    #[test]
    fn tick_participation_caps_by_tick_volume() {
        // tick 级成交量封顶 = 该 tick 的成交增量（无 bar 概念，不乘参与率系数）。
        let o = order(Direction::Buy, OrderType::Market, None, dt(0));
        let mut o2 = o.clone();
        o2.request.qty = 20;
        let m = try_match_tick(&o2, &tick(3000, 100), 5, 0, 1.0);
        assert_eq!(
            m,
            MatchOutcome::Filled {
                price: Price(3000),
                qty: 5
            },
            "tick 级参与率以该 tick 成交增量封顶"
        );
        // 本 tick 无成交（增量 0）→ 继续等待。
        let m2 = try_match_tick(&o, &tick(3000, 100), 0, 0, 1.0);
        assert_eq!(m2, MatchOutcome::Pending);
    }

    #[test]
    fn tick_fok_killed_when_volume_insufficient() {
        let req = OrderRequest::fok(
            "SHFE.rb".parse().unwrap(),
            Direction::Buy,
            yixin_core::Offset::Open,
            Price(3000),
            20,
        );
        // 本 tick 增量 5 < 20 手：FOK 整单撤销。
        let m = try_match_tick(&pending(req), &tick(3000, 100), 5, 0, 1.0);
        assert_eq!(m, MatchOutcome::Killed("FOK 无法全部成交".into()));
    }

    #[test]
    fn tick_limit_up_blocks_market_buy() {
        let mut t = tick(3100, 50);
        t.limit_up = Some(Price(3100));
        let o = order(Direction::Buy, OrderType::Market, None, dt(0));
        assert_eq!(try_match_tick(&o, &t, 10, 0, 0.0), MatchOutcome::Blocked);
        // 卖出方向不受买方涨停限制。
        let o_sell = order(Direction::Sell, OrderType::Market, None, dt(0));
        assert!(matches!(
            try_match_tick(&o_sell, &t, 10, 0, 0.0),
            MatchOutcome::Filled { .. }
        ));
    }

    fn t_dt() -> NaiveDateTime {
        NaiveDate::from_ymd_opt(2026, 11, 13)
            .unwrap()
            .and_hms_opt(9, 0, 30)
            .unwrap()
    }
}
