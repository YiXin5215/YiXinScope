//! CTP 串行查询泵与查询应答：资金、持仓、合约。
//!
//! 柜台同时只允许一个未完成查询（SimNow 连发直接 `-2`），派发由心跳里的
//! 泵统一调度；应答回调只释放闸门并合并批次，不在回调线程补发查询。

use chrono::NaiveDate;
use yixin_core::{
    Account, InstrumentId, Money, OptionSpec, OptionType, Position, Side, SpecSource,
};

use super::{SLOW_QUERY_MS, TdCtx, TdInstrument, cb_cstr, lock, now_ms};
use crate::ffi_td::{self, CtpTradeAccount, CtpTradeClient, CtpTradeInstrument, CtpTradePosition};

/// 一批资金查询中攒下的单条记录（同一投资者可能挂多个资金账户/币种）。
#[derive(Debug)]
pub(super) struct PendingAccount {
    pub(super) account_id: String,
    pub(super) currency_id: String,
    pub(super) raw: CtpTradeAccount,
}

/// 从一批资金回报里挑出主账户记录：优先账号匹配的人民币记录，其次账号
/// 匹配，再次人民币（或空币种），最后余额最大——避免华鑫等分账户柜台的
/// 附属资金账户覆盖真实主账户。
fn select_account<'a>(records: &'a [PendingAccount], user_id: &str) -> &'a PendingAccount {
    records
        .iter()
        .max_by_key(|r| {
            let id_match = !user_id.is_empty() && r.account_id == user_id;
            let cny = r.currency_id.is_empty() || r.currency_id.eq_ignore_ascii_case("CNY");
            (
                id_match as u8,
                cny as u8,
                (r.raw.balance * 100.0).round() as i64,
            )
        })
        .expect("仅在批次非空时调用")
}

/* ------------------------------ 查询请求 ------------------------------ */

pub(super) unsafe fn query_instruments(client: *mut CtpTradeClient, ctx: &TdCtx) -> bool {
    if !lock(&ctx.state).multipliers.is_empty() {
        return true;
    }
    let ret =
        unsafe { ffi_td::ctp_trade_req_qry_instrument(client, std::ptr::null(), std::ptr::null()) };
    if ret <= 0 {
        tracing::debug!(ret, "ReqQryInstrument 失败（乘数将回落到内置表）");
        return false;
    }
    true
}

pub(super) unsafe fn query_account(client: *mut CtpTradeClient, ctx: &TdCtx) -> bool {
    if !lock(&ctx.qry).account.begin(now_ms()) {
        tracing::debug!("ReqQryTradingAccount 跳过：上一笔查询尚未结束");
        return true;
    }
    let broker = cb_cstr(&ctx.cfg.broker_id);
    let investor = cb_cstr(ctx.cfg.investor_id());
    // 多资金账户柜台（如华鑫）必须按资金账号过滤，否则投资者名下的附属
    // 账户记录会覆盖真实主账户；柜台不认过滤条件时回退全量查询。
    let account_id = if lock(&ctx.qry).broad_account {
        String::new()
    } else {
        ctx.cfg.user_id.clone()
    };
    let account = cb_cstr(&account_id);
    let ret = unsafe {
        ffi_td::ctp_trade_req_qry_account(
            client,
            broker.as_ptr(),
            investor.as_ptr(),
            account.as_ptr(),
        )
    };
    if ret <= 0 {
        lock(&ctx.qry).account.finish();
        tracing::warn!(ret, "ReqQryTradingAccount 失败");
        return false;
    }
    true
}

pub(super) unsafe fn query_position(client: *mut CtpTradeClient, ctx: &TdCtx) -> bool {
    if !lock(&ctx.qry).position.begin(now_ms()) {
        tracing::debug!("ReqQryInvestorPosition 跳过：上一笔查询尚未结束");
        return true;
    }
    let broker = cb_cstr(&ctx.cfg.broker_id);
    let investor = cb_cstr(ctx.cfg.investor_id());
    let ret = unsafe {
        ffi_td::ctp_trade_req_qry_position(
            client,
            broker.as_ptr(),
            investor.as_ptr(),
            std::ptr::null(),
        )
    };
    if ret <= 0 {
        lock(&ctx.qry).position.finish();
        tracing::warn!(ret, "ReqQryInvestorPosition 失败");
        return false;
    }
    true
}

pub(super) unsafe fn query_orders(client: *mut CtpTradeClient, ctx: &TdCtx) -> bool {
    let now = now_ms();
    {
        let mut st = lock(&ctx.state);
        if now.saturating_sub(st.orders_query_ms) < SLOW_QUERY_MS {
            return true;
        }
        st.orders_query_ms = now;
    }
    let broker = cb_cstr(&ctx.cfg.broker_id);
    let investor = cb_cstr(ctx.cfg.investor_id());
    let ret =
        unsafe { ffi_td::ctp_trade_req_qry_orders(client, broker.as_ptr(), investor.as_ptr()) };
    if ret <= 0 {
        tracing::debug!(ret, "ReqQryOrder 失败");
        return false;
    }
    true
}

pub(super) unsafe fn query_trades(client: *mut CtpTradeClient, ctx: &TdCtx) -> bool {
    let now = now_ms();
    {
        let mut st = lock(&ctx.state);
        if now.saturating_sub(st.trades_query_ms) < SLOW_QUERY_MS {
            return true;
        }
        st.trades_query_ms = now;
    }
    let broker = cb_cstr(&ctx.cfg.broker_id);
    let investor = cb_cstr(ctx.cfg.investor_id());
    let ret =
        unsafe { ffi_td::ctp_trade_req_qry_trades(client, broker.as_ptr(), investor.as_ptr()) };
    if ret <= 0 {
        tracing::debug!(ret, "ReqQryTrade 失败");
        return false;
    }
    true
}

/* ------------------------------ 查询应答 ------------------------------ */

pub(super) unsafe extern "C" fn on_account(
    _client: *mut CtpTradeClient,
    ud: *mut std::ffi::c_void,
    raw: *const CtpTradeAccount,
    is_last: i32,
) {
    crate::guard_callback("td::on_account", || {
        unsafe { on_account_inner(ud, raw, is_last) };
    });
}

unsafe fn on_account_inner(ud: *mut std::ffi::c_void, raw: *const CtpTradeAccount, is_last: i32) {
    let ctx = unsafe { &*(ud as *const TdCtx) };
    // 只释放查询闸门；下一次查询统一由心跳里的串行泵派发，
    // 不在回调线程里补发（并发/连发会被柜台以 -2 拒绝）。
    lock(&ctx.qry).account.finish();
    if raw.is_null() {
        return;
    }
    // SAFETY: raw 由 CTP 在回调期间持有，只读。
    let raw = unsafe { &*raw };
    let account_id = unsafe { ffi_td::fixed_cstr(&raw.account_id) };
    let currency_id = unsafe { ffi_td::fixed_cstr(&raw.currency_id) };
    let trading_day = unsafe { ffi_td::fixed_cstr(&raw.trading_day) };
    let mut st = lock(&ctx.state);
    // 查询无结果时 C 侧给空结构收尾（与持仓查询一致）：只当批次结束处理，
    // 不当成账户记录。
    if !(account_id.is_empty() && trading_day.is_empty() && raw.pre_balance == 0.0) {
        tracing::info!(
            account_id = %account_id,
            currency = %currency_id,
            balance = raw.balance,
            available = raw.available,
            margin = raw.curr_margin,
            position_profit = raw.position_profit,
            close_profit = raw.close_profit,
            pre_balance = raw.pre_balance,
            "CTP 资金回报"
        );
        st.pending_accounts.push(PendingAccount {
            account_id,
            currency_id,
            raw: *raw,
        });
    }
    if is_last == 0 {
        return;
    }
    let batch = std::mem::take(&mut st.pending_accounts);
    if batch.is_empty() {
        // 过滤查询整批无记录：柜台可能不支持 AccountID/CurrencyID 过滤，
        // 下一轮改用全量查询兜底（日志已由 CTP 层输出错误码）。
        tracing::warn!("CTP 资金查询无记录，回退为不按资金账号过滤");
        drop(st);
        lock(&ctx.qry).broad_account = true;
        return;
    }
    let chosen = select_account(&batch, ctx.cfg.user_id.as_str());
    if batch.len() > 1 {
        tracing::info!(
            chosen = %chosen.account_id,
            currency = %chosen.currency_id,
            records = batch.len(),
            "投资者名下多个资金账户，已按账号/币种择优"
        );
    }
    let chosen_raw = &chosen.raw;
    let account = Account {
        initial_balance: Money::from_yuan(chosen_raw.pre_balance),
        balance: Money::from_yuan(chosen_raw.balance - chosen_raw.position_profit),
        realized_pnl: Money::from_yuan(chosen_raw.close_profit),
        unrealized_pnl: Money::from_yuan(chosen_raw.position_profit),
        commission: Money::from_yuan(chosen_raw.commission),
        slippage: Money::ZERO,
        margin: Money::from_yuan(chosen_raw.curr_margin),
        // 冻结资金（含期权买方市值之外的部分，如冻结手续费）由本地按持仓重算，
        // 这里只把柜台口径的保证金/可用带出来。
        frozen: Money::ZERO,
        equity: Money::from_yuan(chosen_raw.balance),
        available: Money::from_yuan(chosen_raw.available),
    };
    st.account = account;
    // SAFETY: 由 CTP 定宽字符数组转 UTF-8。
    let chosen_day = unsafe { ffi_td::fixed_cstr(&chosen_raw.trading_day) };
    if !chosen_day.is_empty() {
        st.trading_day = chosen_day;
    }
    let now = chrono::Local::now().naive_local();
    st.health.note_event(now);
    st.health.note_query_ok(now);
}

pub(super) unsafe extern "C" fn on_position(
    _client: *mut CtpTradeClient,
    ud: *mut std::ffi::c_void,
    raw: *const CtpTradePosition,
    is_last: i32,
) {
    crate::guard_callback("td::on_position", || {
        unsafe { on_position_inner(ud, raw, is_last) };
    });
}

unsafe fn on_position_inner(ud: *mut std::ffi::c_void, raw: *const CtpTradePosition, is_last: i32) {
    let ctx = unsafe { &*(ud as *const TdCtx) };
    if raw.is_null() {
        // 有的柜台把「结束包」单独发成 NULL + is_last，此时本批持仓还留在
        // pending_positions 里，必须先合并再收尾，否则持仓会被整批丢掉。
        if is_last != 0 {
            let mut st = lock(&ctx.state);
            if !st.pending_positions.is_empty() {
                let batch = std::mem::take(&mut st.pending_positions);
                st.positions = merge_positions(&batch, &st.multipliers, &*ctx.specs);
                st.last_positions = batch;
                let now = chrono::Local::now().naive_local();
                st.health.note_event(now);
                st.health.note_query_ok(now);
                tracing::info!(
                    rows = st.last_positions.len(),
                    positions = st.positions.len(),
                    detail = %position_summary(&st.positions),
                    "CTP 持仓查询完成"
                );
            } else {
                tracing::info!(rows = 0, "CTP 持仓查询完成（柜台无持仓）");
            }
        }
        if is_last != 0 {
            lock(&ctx.qry).position.finish();
        }
        return;
    }
    // SAFETY: raw 由 CTP 在回调期间持有，只读。
    let raw = unsafe { &*raw };
    let finished = {
        let mut st = lock(&ctx.state);
        // SAFETY: 定长字符数组，只读。
        if !unsafe { ffi_td::fixed_cstr(&raw.instrument_id) }.is_empty() {
            st.pending_positions.push(*raw);
        }
        is_last != 0
    };
    if !finished {
        return;
    }
    {
        let mut st = lock(&ctx.state);
        let batch = std::mem::take(&mut st.pending_positions);
        st.positions = merge_positions(&batch, &st.multipliers, &*ctx.specs);
        st.last_positions = batch;
        let now = chrono::Local::now().naive_local();
        st.health.note_event(now);
        st.health.note_query_ok(now);
        tracing::info!(
            rows = st.last_positions.len(),
            positions = st.positions.len(),
            detail = %position_summary(&st.positions),
            "CTP 持仓查询完成"
        );
    }
    // 释放查询闸门；补发由心跳里的串行查询泵负责，回调线程不再发请求。
    lock(&ctx.qry).position.finish();
}

pub(super) unsafe extern "C" fn on_instrument(
    _client: *mut CtpTradeClient,
    ud: *mut std::ffi::c_void,
    raw: *const CtpTradeInstrument,
    is_last: i32,
) {
    crate::guard_callback("td::on_instrument", || {
        unsafe { on_instrument_inner(ud, raw, is_last) };
    });
}

unsafe fn on_instrument_inner(
    ud: *mut std::ffi::c_void,
    raw: *const CtpTradeInstrument,
    is_last: i32,
) {
    if raw.is_null() {
        return;
    }
    let ctx = unsafe { &*(ud as *const TdCtx) };
    // SAFETY: raw 由 CTP 在回调期间持有，只读。
    let raw = unsafe { &*raw };
    let instrument = unsafe { ffi_td::fixed_cstr(&raw.instrument_id) };
    if !instrument.is_empty() && raw.volume_multiple > 0 {
        let exchange = unsafe { ffi_td::fixed_cstr(&raw.exchange_id) };
        let mut st = lock(&ctx.state);
        st.multipliers
            .insert(instrument.clone(), raw.volume_multiple as i64);
        let is_option = raw.product_class == b'2' as i8;
        let is_futures = raw.product_class == b'1' as i8 || raw.product_class == 0;
        // 期权元数据：标的、看涨看跌、行权价、到期日；已停止交易的合约不入表。
        let option = if is_option && raw.is_trading != 0 {
            let underlying = unsafe { ffi_td::fixed_cstr(&raw.underlying_instr_id) };
            let expiry = unsafe { ffi_td::fixed_cstr(&raw.expire_date) };
            OptionType::from_ctp(raw.options_type).and_then(|option_type| {
                (!underlying.is_empty() && raw.strike_price > 0.0).then(|| OptionSpec {
                    option_type,
                    strike_price: raw.strike_price,
                    underlying: InstrumentId::new(exchange.clone(), underlying),
                    expiry_date: parse_ctp_date(&expiry),
                    sell_margin_rate: None,
                })
            })
        } else {
            None
        };
        // 组合合约等其它产品类型不进合约表；无法反解析的代码（如中金所
        // IO 期权）也跳过，避免污染 instruments.toml。
        let id = InstrumentId::new(exchange.clone(), instrument.as_str());
        let round_trip = id.to_string().parse::<InstrumentId>().is_ok();
        let keep = (is_futures || option.is_some()) && round_trip;
        if raw.price_tick > 0.0 && keep {
            st.instruments.push(TdInstrument {
                instrument: id,
                exchange,
                tick_size: raw.price_tick,
                multiplier: raw.volume_multiple as i64,
                option,
            });
        }
    }
    if is_last == 0 {
        return;
    }
    // 乘数到齐后重算上一批持仓的均价。
    let mut st = lock(&ctx.state);
    st.instruments_ready = true;
    if !st.last_positions.is_empty() {
        let raws = st.last_positions.clone();
        st.positions = merge_positions(&raws, &st.multipliers, &*ctx.specs);
    }
}

/// CTP 日期 `YYYYMMDD` → `NaiveDate`；空串或非法值返回 `None`。
fn parse_ctp_date(text: &str) -> Option<NaiveDate> {
    if text.len() != 8 {
        return None;
    }
    NaiveDate::parse_from_str(text, "%Y%m%d").ok()
}

/// 把 CTP 的持仓回报合并成领域持仓（今昨仓、多空分别累加）。
fn merge_positions(
    raws: &[CtpTradePosition],
    multipliers: &std::collections::HashMap<String, i64>,
    specs: &dyn SpecSource,
) -> Vec<Position> {
    struct Acc {
        today: i64,
        yesterday: i64,
        cost: f64,
        margin: f64,
        pnl: f64,
    }
    let mut map: std::collections::HashMap<(String, Side), Acc> = std::collections::HashMap::new();
    for raw in raws {
        let instrument = unsafe { ffi_td::fixed_cstr(&raw.instrument_id) };
        if instrument.is_empty() {
            continue;
        }
        let exchange = unsafe { ffi_td::fixed_cstr(&raw.exchange_id) };
        let side = match raw.posi_direction as u8 {
            b'2' => Side::Long,
            b'3' => Side::Short,
            _ => {
                // 净持仓：正数为多、负数为空。
                if raw.position >= 0 {
                    Side::Long
                } else {
                    Side::Short
                }
            }
        };
        let acc = map
            .entry((format!("{exchange}.{instrument}"), side))
            .or_insert(Acc {
                today: 0,
                yesterday: 0,
                cost: 0.0,
                margin: 0.0,
                pnl: 0.0,
            });
        let pos = (raw.position as i64).abs();
        let today = (raw.today_position as i64).abs();
        acc.today += today;
        acc.yesterday += (pos - today).max(0);
        acc.cost += raw.position_cost;
        acc.margin += raw.use_margin;
        acc.pnl += raw.position_profit;
    }

    let mut out: Vec<Position> = map
        .into_iter()
        .map(|((composite, side), acc)| {
            let qty = acc.today + acc.yesterday;
            let (exchange, symbol) = composite
                .split_once('.')
                .unwrap_or(("", composite.as_str()));
            let instrument = InstrumentId::new(exchange, symbol);
            // 乘数缓存以裸合约代码为键（与 `on_instrument` 写入一致）。
            // 合约表查询未完成（超时/被柜台拒绝）时缓存为空，此时回退本地
            // 合约规格；否则均价会按错误乘数折算，进而把保证金放大到离谱
            // 的规模（如 sc 乘数 1000 被当成 10，保证金 ×100），可用资金
            // 变负后风控持续拒单，算法单恢复后立刻再次挂起。
            let multiplier = multipliers
                .get(symbol)
                .copied()
                .or_else(|| specs.spec(&instrument).map(|s| s.multiplier))
                .unwrap_or(10)
                .max(1);
            Position {
                instrument,
                side,
                today_qty: acc.today,
                yesterday_qty: acc.yesterday,
                avg_price: if qty > 0 {
                    acc.cost / (qty as f64 * multiplier as f64)
                } else {
                    0.0
                },
                margin: Money::from_yuan(acc.margin),
                float_pnl: Money::from_yuan(acc.pnl),
            }
        })
        .collect();
    out.sort_by(|a, b| a.instrument.to_string().cmp(&b.instrument.to_string()));
    out
}

/// 持仓摘要，便于在日志里核对柜台回报。
fn position_summary(positions: &[Position]) -> String {
    positions
        .iter()
        .map(|p| {
            let side = match p.side {
                Side::Long => "多",
                Side::Short => "空",
            };
            format!("{} {} {}手", p.instrument, side, p.qty())
        })
        .collect::<Vec<_>>()
        .join(", ")
}
