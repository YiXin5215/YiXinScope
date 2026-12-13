//! 账户簿：持仓、资金、手续费、保证金、已实现/浮动盈亏。
//!
//! 金额一律用「分」整数累加；价格差用 tick 整数换算，避免 0.1+0.2 类漂移。

use std::collections::HashMap;

use chrono::{NaiveDate, NaiveDateTime};
use yixin_core::{
    Account, Direction, InstrumentId, InstrumentSpec, Money, Offset, OptionType, OrderId, Position,
    Price, Side, SpecSource, Trade,
};

use crate::errors::{EngineError, Result};

#[derive(Debug, Clone)]
pub struct AccountBook {
    initial: Money,
    balance: Money,
    realized: Money,
    commission: Money,
    slippage: Money,
    margin: Money,
    /// 已计入权益但不可动用的资金：期权买方持仓的权利金市值。
    ///
    /// 与 `margin` 分开记账：保证金参与风控占用率，冻结只影响可用资金。
    frozen: Money,
    turnover: Money,
    positions: HashMap<(InstrumentId, Side), Position>,
    account: Account,
    day: Option<NaiveDate>,
    day_start_equity: Money,
    /// 日初权益来源：`None` 表示仍是本地初始资金；`Some(day)` 表示当日已
    /// 从柜台权益同步过，避免 CTP 会话把配置初始资金误当日基准。
    day_start_source: Option<NaiveDate>,
    trades_today: usize,
    /// 对锁保证金优惠比例（0~1）：账户内期货多空双向对冲部分按比例减免。
    ///
    /// 0 = 双边足额（默认，旧行为）；1 = 纯大边保证金（对锁部分全免）。
    /// 跨期组合按交易所规则天然享受大边优惠，跨品种组合的优惠比率因交易所
    /// 而异，统一用该比例近似。只应在纯对锁组合的本地账户（回测/模拟）开启：
    /// 实盘 CTP 的组合保证金由交易所结算，本地再打折会与柜台口径分叉。
    margin_discount: f64,
}

impl AccountBook {
    pub fn new(initial: Money) -> Self {
        AccountBook {
            initial,
            balance: initial,
            realized: Money::ZERO,
            commission: Money::ZERO,
            slippage: Money::ZERO,
            margin: Money::ZERO,
            frozen: Money::ZERO,
            turnover: Money::ZERO,
            positions: HashMap::new(),
            account: Account::new(initial),
            day: None,
            day_start_equity: initial,
            day_start_source: None,
            trades_today: 0,
            margin_discount: 0.0,
        }
    }

    /// 设置对锁保证金优惠比例；超出 0~1 的值夹回边界。
    pub fn set_margin_discount(&mut self, ratio: f64) {
        self.margin_discount = ratio.clamp(0.0, 1.0);
    }

    pub fn initial(&self) -> Money {
        self.initial
    }

    pub fn account(&self) -> Account {
        self.account
    }

    pub fn realized(&self) -> Money {
        self.realized
    }

    pub fn commission(&self) -> Money {
        self.commission
    }

    pub fn slippage(&self) -> Money {
        self.slippage
    }

    pub fn turnover(&self) -> Money {
        self.turnover
    }

    pub fn trades_today(&self) -> usize {
        self.trades_today
    }

    pub fn day_start_equity(&self) -> Money {
        self.day_start_equity
    }

    /// 以最新价计算当日盈亏（含浮盈）。
    pub fn day_pnl(&self) -> Money {
        self.account.equity - self.day_start_equity
    }

    pub fn position(&self, id: &InstrumentId, side: Side) -> Option<&Position> {
        self.positions.get(&(id.clone(), side))
    }

    /// 净持仓（多 - 空）。
    pub fn net_qty(&self, id: &InstrumentId) -> i64 {
        let long = self.position(id, Side::Long).map(|p| p.qty()).unwrap_or(0);
        let short = self.position(id, Side::Short).map(|p| p.qty()).unwrap_or(0);
        long - short
    }

    pub fn positions(&self) -> Vec<Position> {
        let mut v: Vec<Position> = self.positions.values().cloned().collect();
        v.sort_by(|a, b| {
            a.instrument
                .to_string()
                .cmp(&b.instrument.to_string())
                .then_with(|| a.side.sign().cmp(&b.side.sign()))
        });
        v
    }

    /// 用柜台快照覆盖资金与持仓（CTP 会话周期同步）。
    ///
    /// 只同步持仓与资金口径，不动交易日/日初权益，避免日内亏损熔断被反复重置。
    /// 柜台 `balance` 已包含平仓盈亏与手续费，因此本地 `realized`/`commission`
    /// 归零，保证 `balance = initial` 不被重复扣减。
    pub fn sync_from_gateway(&mut self, account: Account, positions: Vec<Position>) {
        self.initial = account.balance;
        self.balance = account.balance;
        self.realized = Money::ZERO;
        self.commission = Money::ZERO;
        self.slippage = Money::ZERO;
        self.margin = account.margin;
        self.frozen = Money::ZERO;
        self.positions = positions
            .into_iter()
            .filter(|p| !p.is_empty())
            .map(|p| ((p.instrument.clone(), p.side), p))
            .collect();
        self.account = account;
        // 当日首次同步时以柜台权益为日内基准：本地引擎可能已按配置初始
        // 资金设定了 day，但真实账户权益与之无关（如实盘账户只有 88 元），
        // 不刷新会立刻误报「日内亏损 99 万」并熔断开仓。
        if self.day.is_none() || self.day_start_source != self.day {
            self.day_start_equity = account.equity;
            self.day_start_source = self.day;
        }
    }

    /// 累计滑点成本（仅统计口径：真实成本已体现在成交价里，不重复扣减余额）。
    pub fn add_slippage(&mut self, cost: Money) {
        self.slippage += cost;
        self.recompute();
    }

    /// 交易日切换：今仓转昨仓，重置日内基准。
    pub fn settle(&mut self, last_equity: Money) {
        for p in self.positions.values_mut() {
            p.settle();
        }
        self.day_start_equity = last_equity;
        self.trades_today = 0;
    }

    pub fn set_day(&mut self, day: NaiveDate) {
        if self.day != Some(day) {
            if self.day.is_some() {
                self.settle(self.account.equity);
            }
            self.day = Some(day);
            self.day_start_equity = self.account.equity;
            self.trades_today = 0;
        }
    }

    /// 用最新价重算浮盈、保证金、冻结、权益。
    ///
    /// 保证金优惠只在账户层做：期货多空两腿的保证金按 `min(多侧, 空侧) ×
    /// discount` 减免（大边口径），单腿 `Position.margin` 保持足额单腿口径——
    /// 平仓释放、保证金占用率的展示都以单腿为准，优惠体现为账户可用资金变多。
    ///
    /// 期权买方不占保证金，但其市值已计入权益，必须单独计作 `frozen`，
    /// 否则可用资金会被高估成「权益全额」，下单时会超出柜台真实可用。
    pub fn mark(&mut self, last_prices: &HashMap<InstrumentId, Price>, specs: &dyn SpecSource) {
        let mut unrealized_cents = 0i64;
        let mut margin_cents = 0i64;
        let mut frozen_cents = 0i64;
        let mut fut_long = 0i64;
        let mut fut_short = 0i64;
        for ((id, side), p) in &self.positions {
            let spec = match specs.spec(id) {
                Some(s) => s,
                None => continue,
            };
            let price = last_prices.get(id).map(|p| p.to_f64(spec.tick_size));
            let price = price.unwrap_or(p.avg_price);
            unrealized_cents += p.unrealized_cents(price, spec.multiplier);
            // 期权卖方保证金跟随标的期货价格；标的缺失时按行权价兜底。
            let underlying_price = spec.option.as_ref().and_then(|o| {
                let uspec = specs.spec(&o.underlying)?;
                last_prices
                    .get(&o.underlying)
                    .map(|p| p.to_f64(uspec.tick_size))
            });
            let m = spec
                .position_margin(
                    Price::from_f64(price, spec.tick_size),
                    Price::from_f64(p.avg_price, spec.tick_size),
                    p.qty(),
                    *side,
                    underlying_price,
                )
                .cents();
            margin_cents += m;
            // 期权买方：市值是资产不是保证金，单独冻结。
            if *side == Side::Long && spec.is_option() {
                frozen_cents += spec
                    .notional(Price::from_f64(price, spec.tick_size), p.qty())
                    .cents();
            }
            // 对锁优惠只算期货腿：期权买卖双方的权利金结构不同，不适用大边口径。
            if spec.option.is_none() {
                match side {
                    Side::Long => fut_long += m,
                    Side::Short => fut_short += m,
                }
            }
        }
        if self.margin_discount > 0.0 && fut_long > 0 && fut_short > 0 {
            let hedge = fut_long.min(fut_short) as f64;
            margin_cents -= (hedge * self.margin_discount).round() as i64;
        }
        self.margin = Money(margin_cents);
        self.frozen = Money(frozen_cents);
        self.account.unrealized_pnl = Money(unrealized_cents);
        self.account.margin = self.margin;
        self.account.frozen = self.frozen;
        self.account.realized_pnl = self.realized;
        self.account.commission = self.commission;
        self.account.slippage = self.slippage;
        self.balance = self.initial + self.realized - self.commission;
        self.account.balance = self.balance;
        self.account.recompute_equity();
        if self.day.is_none() {
            self.day_start_equity = self.account.equity;
        }
    }

    /// 到期期权现金结算：按标的最后价计算内在价值，按平仓处理。
    ///
    /// 只处理 `trading_day > 到期日` 的持仓；到期日当天仍可正常交易。
    /// 返回结算产生的成交流水，调用方负责计入报表/对外推送。
    pub fn expire_options(
        &mut self,
        trading_day: NaiveDate,
        ts: NaiveDateTime,
        last_prices: &HashMap<InstrumentId, Price>,
        specs: &dyn SpecSource,
        trade_seq: &mut u64,
    ) -> Vec<Trade> {
        let expired: Vec<(InstrumentId, Side)> = self
            .positions
            .iter()
            .filter_map(|((id, side), p)| {
                let spec = specs.spec(id)?;
                let opt = spec.option.as_ref()?;
                let expiry = opt.expiry_date?;
                (p.qty() > 0 && trading_day > expiry).then(|| (id.clone(), *side))
            })
            .collect();

        let mut out = Vec::new();
        for (id, side) in expired {
            let Some(spec) = specs.spec(&id) else {
                continue;
            };
            let Some(opt) = spec.option.as_ref() else {
                continue;
            };
            let forward = match (
                specs.spec(&opt.underlying),
                last_prices.get(&opt.underlying),
            ) {
                (Some(uspec), Some(price)) => price.to_f64(uspec.tick_size),
                _ => opt.strike_price,
            };
            let intrinsic = match opt.option_type {
                OptionType::Call => (forward - opt.strike_price).max(0.0),
                OptionType::Put => (opt.strike_price - forward).max(0.0),
            };
            let Some(pos) = self.positions.get(&(id.clone(), side)) else {
                continue;
            };
            let qty = pos.qty();
            if qty <= 0 {
                continue;
            }
            let (direction, offset) = match side {
                Side::Long => (Direction::Sell, Offset::Close),
                Side::Short => (Direction::Buy, Offset::Close),
            };
            *trade_seq += 1;
            if let Ok(trade) = self.apply_fill(
                &spec,
                &id,
                0,
                direction,
                offset,
                Price::from_f64(intrinsic, spec.tick_size),
                qty,
                ts,
                trading_day,
                *trade_seq,
                true,
            ) {
                out.push(trade);
            }
        }
        out
    }

    fn recompute(&mut self) {
        self.account.realized_pnl = self.realized;
        self.account.commission = self.commission;
        self.account.slippage = self.slippage;
        self.account.margin = self.margin;
        self.account.frozen = self.frozen;
        self.account.balance = self.balance;
        self.account.recompute_equity();
    }

    /// 成交入账，返回标准成交流水。
    ///
    /// 平仓数量超出持仓直接报错——这是回测最容易被掩盖的错误。
    #[allow(clippy::too_many_arguments)]
    pub fn apply_fill(
        &mut self,
        spec: &InstrumentSpec,
        instrument: &InstrumentId,
        order_id: OrderId,
        direction: Direction,
        offset: Offset,
        price: Price,
        qty: i64,
        ts: NaiveDateTime,
        trading_day: NaiveDate,
        trade_seq: u64,
        prefer_today: bool,
    ) -> Result<Trade> {
        if qty <= 0 {
            return Err(EngineError::Internal("成交手数必须大于 0".into()));
        }
        let tick_size = spec.tick_size;
        let price_f = price.to_f64(tick_size);
        let notional = spec.notional(price, qty);
        self.turnover += notional;

        if offset == Offset::Open {
            let side = if direction == Direction::Buy {
                Side::Long
            } else {
                Side::Short
            };
            let pos = self
                .positions
                .entry((instrument.clone(), side))
                .or_insert_with(|| Position::new(instrument.clone(), side));
            pos.add(qty, price_f);
            let fee = spec.commission(price, qty, offset, false);
            self.commission += fee;
            self.trades_today += 1;
            self.recompute();
            return Ok(Trade {
                id: format!("T{trade_seq}"),
                order_id,
                instrument: instrument.clone(),
                trading_day,
                direction,
                offset,
                price,
                qty,
                ts,
                commission: fee,
                realized_pnl: Money::ZERO,
                combo: None,
            });
        }

        // 平仓：卖出平多 / 买入平空
        let side = if direction == Direction::Sell {
            Side::Long
        } else {
            Side::Short
        };
        let key = (instrument.clone(), side);
        let pos = self
            .positions
            .get_mut(&key)
            .ok_or(EngineError::InsufficientPosition { need: qty, have: 0 })?;
        let have = pos.qty();
        if qty > have {
            return Err(EngineError::InsufficientPosition { need: qty, have });
        }
        let avg = pos.avg_price;
        let prefer = match offset {
            Offset::CloseToday => true,
            Offset::CloseYesterday => false,
            _ => prefer_today,
        };
        let (closed_today, closed_yesterday) = pos
            .reduce(qty, prefer)
            .ok_or(EngineError::InsufficientPosition { need: qty, have })?;
        if offset == Offset::CloseToday && closed_today < qty {
            return Err(EngineError::InsufficientPosition {
                need: qty,
                have: pos.today_qty,
            });
        }
        if pos.is_empty() {
            self.positions.remove(&key);
        }

        let fee_today = spec.commission(price, closed_today, Offset::CloseToday, true);
        let fee_yesterday = spec.commission(price, closed_yesterday, Offset::Close, false);
        let fee = fee_today + fee_yesterday;

        let pnl_cents =
            ((price_f - avg) * side.sign() as f64 * spec.multiplier as f64 * qty as f64 * 100.0)
                .round() as i64;
        let realized = Money(pnl_cents);

        self.realized += realized;
        self.commission += fee;
        self.trades_today += 1;
        self.recompute();

        Ok(Trade {
            id: format!("T{trade_seq}"),
            order_id,
            instrument: instrument.clone(),
            trading_day,
            direction,
            offset,
            price,
            qty,
            ts,
            commission: fee,
            realized_pnl: realized,
            combo: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yixin_core::CommissionRate;

    fn spec() -> InstrumentSpec {
        InstrumentSpec {
            id: "SHFE.rb".parse().unwrap(),
            name: "螺纹钢".into(),
            tick_size: 1.0,
            multiplier: 10,
            margin_rate: 0.10,
            commission_open: CommissionRate::Ratio(0.0001),
            commission_close: CommissionRate::Ratio(0.0001),
            commission_close_today: Some(CommissionRate::Ratio(0.0003)),
            session: vec![],
            price_limit_pct: 0.07,
            option: None,
        }
    }

    fn ts() -> NaiveDateTime {
        NaiveDate::from_ymd_opt(2026, 11, 13)
            .unwrap()
            .and_hms_opt(9, 1, 0)
            .unwrap()
    }

    fn day() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 11, 13).unwrap()
    }

    fn id() -> InstrumentId {
        "SHFE.rb".parse().unwrap()
    }

    fn specs() -> crate::SimpleSpecs {
        crate::SimpleSpecs::new(vec![spec()])
    }

    fn book_with_position() -> AccountBook {
        let mut b = AccountBook::new(Money::from_yuan(100_000.0));
        let s = spec();
        b.set_day(day());
        b.apply_fill(
            &s,
            &id(),
            1,
            Direction::Buy,
            Offset::Open,
            Price(3000),
            2,
            ts(),
            day(),
            1,
            true,
        )
        .unwrap();
        b
    }

    #[test]
    fn open_deducts_commission() {
        let mut b = book_with_position();
        let prices = HashMap::from([(id(), Price(3000))]);
        b.mark(&prices, &specs());
        // 手续费 60000 * 0.0001 = 6 元
        assert_eq!(b.commission(), Money::from_yuan(6.0));
        assert_eq!(b.account().unrealized_pnl, Money::ZERO);
        assert_eq!(b.account().equity, Money::from_yuan(99_994.0));
        // 保证金 60_000 * 0.1 = 6_000
        assert_eq!(b.account().margin, Money::from_yuan(6_000.0));
        assert_eq!(b.account().available, Money::from_yuan(93_994.0));
    }

    #[test]
    fn mark_to_market_profit() {
        let mut b = book_with_position();
        let prices = HashMap::from([(id(), Price(3010))]);
        b.mark(&prices, &specs());
        // 10 tick * 10 乘数 * 2 手 = 200 元
        assert_eq!(b.account().unrealized_pnl, Money::from_yuan(200.0));
    }

    #[test]
    fn hedge_margin_discount_uses_large_side() {
        let hc: InstrumentId = "SHFE.hc".parse().unwrap();
        let mut hc_spec = spec();
        hc_spec.id = hc.clone();
        hc_spec.name = "SHFE.hc".to_string();
        let all = crate::SimpleSpecs::new(vec![spec(), hc_spec.clone()]);

        // rb 多 2 手、hc 空 2 手，各按 3000 保证金 6_000 元。
        let build = |discount: f64,
                     hc_spec: &yixin_core::InstrumentSpec,
                     hc: &InstrumentId|
         -> AccountBook {
            let mut b = AccountBook::new(Money::from_yuan(100_000.0));
            b.set_margin_discount(discount);
            b.set_day(day());
            b.apply_fill(
                &spec(),
                &id(),
                1,
                Direction::Buy,
                Offset::Open,
                Price(3000),
                2,
                ts(),
                day(),
                1,
                true,
            )
            .unwrap();
            b.apply_fill(
                hc_spec,
                hc,
                1,
                Direction::Sell,
                Offset::Open,
                Price(3000),
                2,
                ts(),
                day(),
                1,
                true,
            )
            .unwrap();
            b
        };
        let prices = HashMap::from([(id(), Price(3000)), (hc.clone(), Price(3000))]);

        // 0 = 双边足额（旧行为）：6_000 + 6_000。
        let mut full = build(0.0, &hc_spec, &hc);
        full.mark(&prices, &all);
        assert_eq!(full.account().margin, Money::from_yuan(12_000.0));
        // 1 = 纯大边：对锁部分全免，只收较大一边。
        let mut large = build(1.0, &hc_spec, &hc);
        large.mark(&prices, &all);
        assert_eq!(large.account().margin, Money::from_yuan(6_000.0));
        // 部分优惠按比例减免。
        let mut half = build(0.5, &hc_spec, &hc);
        half.mark(&prices, &all);
        assert_eq!(half.account().margin, Money::from_yuan(9_000.0));
    }

    #[test]
    fn close_realizes_pnl_and_uses_close_fee() {
        let mut b = book_with_position();
        let s = spec();
        let t = b
            .apply_fill(
                &s,
                &id(),
                2,
                Direction::Sell,
                Offset::CloseToday,
                Price(3010),
                1,
                ts(),
                day(),
                2,
                true,
            )
            .unwrap();
        assert_eq!(t.realized_pnl, Money::from_yuan(100.0));
        // 平今费率 0.0003 * 30100 = 9.03 元
        assert_eq!(t.commission, Money::from_yuan(9.03));
        assert_eq!(b.net_qty(&id()), 1);
        assert_eq!(b.position(&id(), Side::Long).unwrap().today_qty, 1);
    }

    #[test]
    fn over_close_is_rejected() {
        let mut b = book_with_position();
        let err = b
            .apply_fill(
                &spec(),
                &id(),
                3,
                Direction::Sell,
                Offset::Close,
                Price(3000),
                5,
                ts(),
                day(),
                3,
                true,
            )
            .unwrap_err();
        assert!(matches!(err, EngineError::InsufficientPosition { .. }));
    }

    #[test]
    fn settle_moves_today_to_yesterday() {
        let mut b = book_with_position();
        b.settle(Money::from_yuan(100_000.0));
        let p = b.position(&id(), Side::Long).unwrap();
        assert_eq!(p.today_qty, 0);
        assert_eq!(p.yesterday_qty, 2);
    }

    #[test]
    fn close_yesterday_uses_normal_fee() {
        let mut b = book_with_position();
        b.settle(Money::from_yuan(100_000.0));
        let t = b
            .apply_fill(
                &spec(),
                &id(),
                4,
                Direction::Sell,
                Offset::CloseYesterday,
                Price(3010),
                1,
                ts(),
                day(),
                4,
                true,
            )
            .unwrap();
        // 平昨费率 0.0001 * 30100 = 3.01
        assert_eq!(t.commission, Money::from_yuan(3.01));
    }

    fn option_spec() -> InstrumentSpec {
        let mut s = spec();
        s.id = "rb2612C2750".parse().unwrap();
        s.tick_size = 0.2;
        s.margin_rate = 0.10;
        s.option = Some(yixin_core::OptionSpec {
            option_type: OptionType::Call,
            strike_price: 2750.0,
            underlying: "rb2612".parse().unwrap(),
            expiry_date: NaiveDate::from_ymd_opt(2026, 12, 5),
            sell_margin_rate: None,
        });
        s
    }

    fn underlying_spec() -> InstrumentSpec {
        let mut s = spec();
        s.id = "rb2612".parse().unwrap();
        s.margin_rate = 0.10;
        s
    }

    fn option_specs() -> crate::SimpleSpecs {
        crate::SimpleSpecs::new(vec![underlying_spec(), option_spec()])
    }

    #[test]
    fn option_buyer_freezes_premium_while_seller_posts_margin() {
        let opt = option_spec();
        let oid: InstrumentId = opt.id.clone();
        let uid: InstrumentId = "rb2612".parse().unwrap();

        // 买方：不占保证金，但市值（24 元 × 10 乘数 × 2 手 = 480）被冻结，
        // 否则可用资金会被高估成整个权益。
        let mut long = AccountBook::new(Money::from_yuan(100_000.0));
        long.set_day(day());
        long.apply_fill(
            &opt,
            &oid,
            1,
            Direction::Buy,
            Offset::Open,
            Price(100),
            2,
            ts(),
            day(),
            1,
            false,
        )
        .unwrap();
        let prices = HashMap::from([(oid.clone(), Price(120)), (uid.clone(), Price(3000))]);
        long.mark(&prices, &option_specs());
        assert_eq!(long.account().margin, Money::ZERO, "买方不占保证金");
        assert_eq!(long.account().frozen, Money::from_yuan(480.0));
        // 标的上涨带来的权利金浮盈：(120-100)*0.2*10*2 = 80。
        assert_eq!(long.account().unrealized_pnl, Money::from_yuan(80.0));
        // 可用 = 权益 − 冻结（权益本身还扣了开仓手续费，这里不写死具体值）。
        assert_eq!(
            long.account().available,
            long.account().equity - Money::from_yuan(480.0)
        );

        // 卖方：标的 3000 * 10 * 2 * 10% = 6000 元保证金。
        let mut short = AccountBook::new(Money::from_yuan(100_000.0));
        short.set_day(day());
        short
            .apply_fill(
                &opt,
                &oid,
                1,
                Direction::Sell,
                Offset::Open,
                Price(100),
                2,
                ts(),
                day(),
                1,
                false,
            )
            .unwrap();
        short.mark(&prices, &option_specs());
        assert_eq!(short.account().margin, Money::from_yuan(6000.0));
    }

    #[test]
    fn expired_option_settles_at_intrinsic_value() {
        let opt = option_spec();
        let oid: InstrumentId = opt.id.clone();
        let mut b = AccountBook::new(Money::from_yuan(100_000.0));
        b.set_day(day());
        b.apply_fill(
            &opt,
            &oid,
            1,
            Direction::Buy,
            Offset::Open,
            Price(100),
            2,
            ts(),
            day(),
            1,
            false,
        )
        .unwrap();

        let expiry_day = NaiveDate::from_ymd_opt(2026, 12, 6).unwrap();
        let prices = HashMap::from([("rb2612".parse::<InstrumentId>().unwrap(), Price(3000))]);
        let mut seq = 1;
        let trades = b.expire_options(expiry_day, ts(), &prices, &option_specs(), &mut seq);
        assert_eq!(trades.len(), 1);
        assert!(b.positions().is_empty());
        // 内在价值 250 元，成本 20 元，2 手 * 10 乘数 = 4600 元（未计手续费）。
        assert!(b.account().realized_pnl.yuan() > 4_000.0);
    }
}
