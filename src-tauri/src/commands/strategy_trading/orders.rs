//! 下单、撤改单、平仓、算法单、风控急停与持仓快照查询。

use serde::{Deserialize, Serialize};
use tauri::State;
use yixin_core::{Direction, Offset, OrderRequest, Price, Side, SpecSource};
use yixin_scope_engine::{BatchCancelReport, CancelScope, StopLevels};
use yixin_scope_mod_strategy_trading::{close_legs, PositionStore, StoredPositionSnapshot};

use crate::state::{err, AppState};

/// 前端手工下单：价格以「元」传入，后端按合约 tick 整数化。
#[derive(Debug, Deserialize, ts_rs::TS)]
pub(crate) struct ManualOrder {
    instrument: String,
    #[ts(type = "\"buy\" | \"sell\"")]
    direction: String,
    #[ts(type = "\"open\" | \"close\" | \"close_today\" | \"close_yesterday\"")]
    offset: String,
    qty: i64,
    #[serde(default)]
    price: Option<f64>,
    /// 为 true 时忽略 price，按市价单处理（兼容旧调用）。
    #[serde(default)]
    market: bool,
    /// 显式订单类型：limit / market / stop / stop_limit / fak / fok。
    /// 缺省时按 `market` 推导。
    #[serde(default)]
    #[ts(type = "\"limit\" | \"market\" | \"stop\" | \"stop_limit\" | \"fak\" | \"fok\" | null")]
    order_type: Option<String>,
    /// 条件单触发价（元）。
    #[serde(default)]
    stop_price: Option<f64>,
    /// 归属组合 ID：组合平仓时由前端携带，成交继承该标签。
    #[serde(default)]
    combo: Option<String>,
}

#[tauri::command]
pub(crate) fn place_order(
    state: State<'_, AppState>,
    order: ManualOrder,
    // 归属账户：为空时落到主会话/默认账户。
    account: Option<String>,
) -> Result<Option<u64>, String> {
    let id: yixin_core::InstrumentId = order
        .instrument
        .parse()
        .map_err(|e| format!("合约非法 {}: {e}", order.instrument))?;
    let direction = match order.direction.as_str() {
        "buy" => Direction::Buy,
        "sell" => Direction::Sell,
        other => return Err(format!("方向非法: {other}（buy/sell）")),
    };
    let offset = match order.offset.as_str() {
        "open" => Offset::Open,
        "close" => Offset::Close,
        "close_today" => Offset::CloseToday,
        "close_yesterday" => Offset::CloseYesterday,
        other => return Err(format!("开平非法: {other}")),
    };
    if order.qty <= 0 {
        return Err("手数必须大于 0".into());
    }
    let tick = state.specs().tick_size(&id);
    // 订单类型：显式字段优先，缺省时由 market 推导（兼容旧调用点）。
    let kind = match order.order_type.as_deref() {
        Some("limit") => "limit",
        Some("market") => "market",
        Some("stop") => "stop",
        Some("stop_limit") => "stop_limit",
        Some("fak") => "fak",
        Some("fok") => "fok",
        Some(other) => return Err(format!("订单类型非法: {other}")),
        None if order.market => "market",
        None => "limit",
    };
    // 价格先过最小变动价位校验：`Price::from_f64` 会四舍五入，默默改价
    // 等于替用户下单；监管要求「检查出错误并拒绝报单」。
    let stop_price = match order.stop_price.filter(|p| *p > 0.0) {
        Some(p) => Some(aligned_price(tick, p, "触发价", &order.instrument)?),
        None => None,
    };
    let limit_price = match order.price.filter(|p| *p > 0.0) {
        Some(p) => Some(aligned_price(tick, p, "委托价", &order.instrument)?),
        None => None,
    };
    let request = match kind {
        // 条件单：触发价格必填；触发后按市价/限价报单。
        "stop" => OrderRequest::stop(
            id,
            direction,
            offset,
            stop_price.ok_or_else(|| "条件单必须填写触发价".to_string())?,
            order.qty,
        ),
        "stop_limit" => OrderRequest::stop_limit(
            id,
            direction,
            offset,
            stop_price.ok_or_else(|| "条件限价单必须填写触发价".to_string())?,
            limit_price.ok_or_else(|| "条件限价单必须填写委托价".to_string())?,
            order.qty,
        ),
        "fak" | "fok" => {
            let price = limit_price.ok_or_else(|| "FAK/FOK 必须填写价格".to_string())?;
            if kind == "fak" {
                OrderRequest::fak(id, direction, offset, price, order.qty)
            } else {
                OrderRequest::fok(id, direction, offset, price, order.qty)
            }
        }
        "market" => {
            // CTP 的市价单（AnyPrice）只有中金所支持；INE/DCE/CZCE 等会以
            // 「不被支持的报单类型」直接拒单。这些交易所用前端带来的盘口价/
            // 最新价转成限价单，中金所仍保留真正的市价单。
            if id.supports_market_order() {
                OrderRequest::market(id, direction, offset, order.qty)
            } else {
                let price = limit_price
                    .ok_or_else(|| "该交易所不支持市价单，请改用限价并填写价格".to_string())?;
                OrderRequest::limit(id, direction, offset, price, order.qty)
            }
        }
        _ => {
            let price = limit_price.ok_or_else(|| "限价单必须填写价格".to_string())?;
            OrderRequest::limit(id, direction, offset, price, order.qty)
        }
    };
    let session = state.session(account.as_deref())?;
    session.service(|service| service.place(request.with_combo(order.combo)).map_err(err))
}

/// 创建本地算法单（TWAP / POV），返回父单号。
#[tauri::command]
pub(crate) fn spawn_algo(
    state: State<'_, AppState>,
    req: yixin_scope_engine::AlgoRequest,
    account: Option<String>,
) -> Result<u64, String> {
    let session = state.session(account.as_deref())?;
    session.service(|service| service.spawn_algo(req).map_err(err))
}

/// 撤销算法单：撤掉全部活动子单并标记 canceled。
#[tauri::command]
pub(crate) fn cancel_algo(
    state: State<'_, AppState>,
    algo_id: u64,
    account: Option<String>,
) -> Result<(), String> {
    let session = state.session(account.as_deref())?;
    session.service(|service| service.cancel_algo(algo_id).map_err(err))
}

/// 恢复被风控/柜台拒绝后挂起的算法单。
#[tauri::command]
pub(crate) fn resume_algo(
    state: State<'_, AppState>,
    algo_id: u64,
    account: Option<String>,
) -> Result<(), String> {
    let session = state.session(account.as_deref())?;
    session.service(|service| service.resume_algo(algo_id).map_err(err))
}

/// 组合历史模拟 VaR / CVaR：按当前持仓与各合约近 250 个交易日日线计算。
///
/// 缺日线数据的合约跳过并计入覆盖率；空持仓返回全 0 结果而非报错。
#[tauri::command]
pub(crate) fn portfolio_var(
    state: State<'_, AppState>,
    account: Option<String>,
) -> Result<yixin_scope_risk::PortfolioVar, String> {
    let positions = match state.multi.find(account.as_deref()) {
        Some(session) => session.service(|service| Ok(service.positions()))?,
        None => return Ok(yixin_scope_risk::PortfolioVar::default()),
    };
    if positions.is_empty() {
        return Ok(yixin_scope_risk::PortfolioVar::default());
    }
    let data = state.data();
    let specs = state.specs();
    let mut legs: Vec<yixin_scope_risk::VarLeg> = Vec::new();
    let mut skipped = 0usize;
    for pos in positions {
        let Some(spec) = specs.spec(&pos.instrument) else {
            skipped += 1;
            continue;
        };
        let bars = match data.market_bars(&pos.instrument.to_string(), "1d", 251) {
            Ok(bars) if bars.len() >= 30 => bars,
            _ => {
                skipped += 1;
                continue;
            }
        };
        let mut returns = Vec::with_capacity(bars.len());
        let mut prev: Option<f64> = None;
        for bar in &bars {
            let close = bar.close.to_f64(spec.tick_size);
            if let Some(prev) = prev {
                if prev > 0.0 {
                    returns.push((bar.trading_day, close / prev - 1.0));
                }
            }
            prev = Some(close);
        }
        let last = bars
            .last()
            .map(|b| b.close.to_f64(spec.tick_size))
            .unwrap_or(0.0);
        if last <= 0.0 || returns.is_empty() {
            skipped += 1;
            continue;
        }
        // 空头用负收益率参与加权，组合盈亏方向才正确。
        let sign = match pos.side {
            Side::Long => 1.0,
            Side::Short => -1.0,
        };
        let signed = returns.into_iter().map(|(d, r)| (d, r * sign)).collect();
        legs.push(yixin_scope_risk::VarLeg {
            value: last * spec.multiplier as f64 * pos.qty().abs() as f64,
            returns: signed,
        });
    }
    let included = legs.len();
    let total = included + skipped;
    let mut result = yixin_scope_risk::portfolio_var(&legs).unwrap_or_default();
    result.included = included;
    result.skipped = skipped;
    result.coverage = if total > 0 {
        included as f64 / total as f64
    } else {
        1.0
    };
    Ok(result)
}

#[tauri::command]
pub(crate) fn cancel_order(
    state: State<'_, AppState>,
    order_id: u64,
    account: Option<String>,
) -> Result<(), String> {
    let session = state.session(account.as_deref())?;
    session.service(|service| service.cancel(order_id).map_err(err))
}

/// 改价：限价单撤单重发；本地条件单只改触发价（返回原单号）。
#[tauri::command]
pub(crate) fn modify_order(
    state: State<'_, AppState>,
    order_id: u64,
    instrument: String,
    price: f64,
    account: Option<String>,
) -> Result<Option<u64>, String> {
    if !price.is_finite() || price <= 0.0 {
        return Err("改价必须填写正数价格".into());
    }
    let id: yixin_core::InstrumentId = instrument
        .parse()
        .map_err(|e| format!("合约非法 {instrument}: {e}"))?;
    let tick = state.specs().tick_size(&id);
    let price = aligned_price(tick, price, "改价价格", &instrument)?;
    let session = state.session(account.as_deref())?;
    session.service(|service| service.modify(order_id, price).map_err(err))
}

/// 人工急停：停止开仓 + 撤掉全部活动委托，不结束会话。
#[tauri::command]
pub(crate) fn emergency_stop(
    state: State<'_, AppState>,
    reason: Option<String>,
    account: Option<String>,
) -> Result<String, String> {
    let session = state.session(account.as_deref())?;
    session.service(|service| {
        let (ok, failed) = service.emergency_stop(reason).map_err(err)?;
        Ok(if failed == 0 {
            format!("已急停：撤销 {ok} 笔委托，已停止开仓")
        } else {
            format!("已急停：撤销 {ok} 笔，{failed} 笔撤单失败（可能已成交或已终态），请核对持仓")
        })
    })
}

/// 解除人工急停；日亏损/断线/行情断流等熔断仍按各自条件生效。
#[tauri::command]
pub(crate) fn resume_trading(
    state: State<'_, AppState>,
    account: Option<String>,
) -> Result<bool, String> {
    let session = state.session(account.as_deref())?;
    session.service(|service| service.resume_trading().map_err(err))
}

/// 批量撤单：全撤 / 按合约 / 按勾选，只撤单不停开仓。
///
/// 停开仓请用 `emergency_stop`：两个能力分开，对应监管报告的「暂停交易」
/// 与「批量撤单」两个独立测试项。
#[tauri::command]
pub(crate) fn cancel_batch(
    state: State<'_, AppState>,
    scope: CancelScope,
    account: Option<String>,
) -> Result<BatchCancelReport, String> {
    let session = state.session(account.as_deref())?;
    session.service(|service| service.cancel_batch(scope).map_err(err))
}

#[derive(Debug, Serialize, ts_rs::TS)]
pub(crate) struct CloseReport {
    submitted: Vec<u64>,
    rejected: usize,
    reason: Option<String>,
}

/// 最小变动价位校验：非整数倍直接拒绝，而不是四舍五入后报出去。
pub(crate) fn aligned_price(
    tick: f64,
    yuan: f64,
    label: &str,
    instrument: &str,
) -> Result<Price, String> {
    // `Price::from_f64` 对 tick <= 0 有 debug_assert；规格缺失时按 1 元/跳兜底，
    // 与 `InstrumentSpecs::tick_size` 的缺省值保持一致。
    let tick = if tick > 0.0 { tick } else { 1.0 };
    if tick_misaligned(yuan, tick) {
        return Err(format!(
            "{label} {yuan} 不是 {instrument} 最小变动价位 {tick} 的整数倍，请重新填写"
        ));
    }
    Ok(Price::from_f64(yuan, tick))
}

/// 价格是否偏离最小变动价位（非整数倍）。`tick <= 0` 视为未知，不判定；
/// 容差按相对值取，避开 0.5/0.2 这类十进制 tick 的浮点噪声。
fn tick_misaligned(yuan: f64, tick: f64) -> bool {
    if !tick.is_finite() || !yuan.is_finite() || tick <= 0.0 || yuan <= 0.0 {
        return false;
    }
    let steps = yuan / tick;
    (steps - steps.round()).abs() > 1e-6 * steps.max(1.0)
}

/// 平仓：`instrument` 为空表示所有合约，`side` 为空表示多空都平。
///
/// `qty` 为空表示按持仓可平手数全平；`offset` 可选自动/平今/平昨。
#[tauri::command]
pub(crate) fn close_position(
    state: State<'_, AppState>,
    instrument: Option<String>,
    side: Option<String>,
    qty: Option<i64>,
    offset: Option<String>,
    // 归属组合 ID：组合平仓时携带，成交归集回组合账本。
    combo: Option<String>,
    account: Option<String>,
) -> Result<CloseReport, String> {
    let filter_id = instrument
        .as_deref()
        .map(str::parse::<yixin_core::InstrumentId>)
        .transpose()
        .map_err(|e| format!("合约非法: {e}"))?;
    let filter_side = match side.as_deref() {
        None => None,
        Some("long") => Some(Side::Long),
        Some("short") => Some(Side::Short),
        Some(other) => return Err(format!("持仓方向非法: {other}（long/short）")),
    };
    let requested = match offset.as_deref() {
        None | Some("auto") => None,
        Some("close_today") => Some(Offset::CloseToday),
        Some("close_yesterday") => Some(Offset::CloseYesterday),
        Some(other) => {
            return Err(format!(
                "平仓口径非法: {other}（auto/close_today/close_yesterday）"
            ))
        }
    };
    if filter_id.is_none() && filter_side.is_none() && qty.is_some() {
        return Err("批量平仓不支持指定数量".into());
    }
    if qty.is_some_and(|q| q <= 0) {
        return Err("平仓数量必须大于 0".into());
    }

    let session = state.session(account.as_deref())?;
    session.service(|service| {
        let targets: Vec<yixin_core::Position> = service
            .positions()
            .into_iter()
            .filter(|p| !p.is_empty())
            .filter(|p| filter_id.as_ref().is_none_or(|id| &p.instrument == id))
            .filter(|p| filter_side.is_none_or(|s| p.side == s))
            .collect();
        if targets.is_empty() {
            return Err("没有可平的持仓".into());
        }

        // 先完整校验再提交，避免部分持仓已成交、后续才报数量错误。
        let mut plan = Vec::new();
        for position in targets {
            let legs = close_legs(&position, qty, requested).map_err(err)?;
            plan.push((position, legs));
        }

        let mut submitted = Vec::new();
        let mut rejected = 0;
        for (position, legs) in plan {
            let direction = if position.side == Side::Long {
                Direction::Sell
            } else {
                Direction::Buy
            };
            for (n, leg_offset) in legs {
                let request =
                    OrderRequest::market(position.instrument.clone(), direction, leg_offset, n)
                        .with_combo(combo.clone());
                match service.place(request).map_err(err)? {
                    Some(id) => submitted.push(id),
                    None => rejected += 1,
                }
            }
        }
        let reason = service.snapshot().last_reject;
        Ok(CloseReport {
            submitted,
            rejected,
            reason,
        })
    })
}

/// 设置/清除某「合约 + 方向」的独立止损止盈；三项全 0 表示清除覆盖。
#[tauri::command]
pub(crate) fn set_position_stop(
    state: State<'_, AppState>,
    instrument: String,
    side: String,
    stop_loss_ticks: i64,
    take_profit_ticks: i64,
    trailing_ticks: i64,
    account: Option<String>,
) -> Result<(), String> {
    if stop_loss_ticks < 0 || take_profit_ticks < 0 || trailing_ticks < 0 {
        return Err("止损止盈参数不能为负数".into());
    }
    let instrument = instrument
        .parse::<yixin_core::InstrumentId>()
        .map_err(|e| format!("合约非法: {e}"))?;
    let side = match side.as_str() {
        "long" => Side::Long,
        "short" => Side::Short,
        other => return Err(format!("持仓方向非法: {other}（long/short）")),
    };
    let levels = StopLevels {
        stop_loss_ticks,
        take_profit_ticks,
        trailing_ticks,
    };
    let levels = levels.is_enabled().then_some(levels);
    let session = state.session(account.as_deref())?;
    session.service(|service| {
        service
            .set_position_stop(instrument, side, levels)
            .map_err(err)
    })
}

/// 最近一次持仓快照（会话停止后仍可查看）。
#[tauri::command]
pub(crate) fn latest_position_snapshot(
    state: State<'_, AppState>,
    account: String,
) -> Result<Option<StoredPositionSnapshot>, String> {
    PositionStore::new(state.paths.positions_dir())
        .latest(&account)
        .map_err(err)
}

/// 按交易日倒序读取持仓快照。
#[tauri::command]
pub(crate) fn list_position_snapshots(
    state: State<'_, AppState>,
    account: String,
    limit: Option<usize>,
) -> Result<Vec<StoredPositionSnapshot>, String> {
    PositionStore::new(state.paths.positions_dir())
        .history(&account, limit.unwrap_or(30))
        .map_err(err)
}

#[cfg(test)]
mod tick_align_tests {
    use super::{aligned_price, tick_misaligned};

    #[test]
    fn aligned_prices_pass() {
        assert!(!tick_misaligned(3500.0, 1.0));
        assert!(!tick_misaligned(7200.5, 0.5));
        assert!(!tick_misaligned(1.25, 0.05));
        // 0.1/0.2 这类十进制 tick 的浮点噪声不得误杀。
        assert!(!tick_misaligned(4832.6, 0.2));
        assert!(aligned_price(1.0, 3500.0, "委托价", "rb2601").is_ok());
    }

    #[test]
    fn misaligned_prices_are_rejected() {
        assert!(tick_misaligned(3500.5, 1.0), "1 元 tick 不接受 0.5");
        assert!(tick_misaligned(7200.25, 0.5));
        let err = aligned_price(1.0, 3500.5, "委托价", "rb2601").unwrap_err();
        assert!(err.contains("最小变动价位"), "{err}");
        assert!(err.contains("3500.5"), "{err}");
    }

    #[test]
    fn unknown_tick_falls_back_to_one_yuan() {
        // `InstrumentSpecs::tick_size` 缺省回退 1.0；这里保证 aligned_price 不会
        // 因 tick = 0 触发 `Price::from_f64` 的 debug_assert。
        assert!(!tick_misaligned(3500.5, 0.0), "tick 未知时不判定对齐");
        assert!(aligned_price(0.0, 3500.0, "委托价", "rb2601").is_ok());
        assert!(
            aligned_price(0.0, 3500.5, "委托价", "rb2601").is_err(),
            "回退 1 元/跳后仍按对齐校验"
        );
    }
}

#[cfg(test)]
mod close_legs_tests {
    use super::close_legs;
    use yixin_core::{InstrumentId, Offset, Position, Side};

    fn position(instrument: &str, today: i64, yesterday: i64) -> Position {
        let mut p = Position::new(instrument.parse::<InstrumentId>().unwrap(), Side::Long);
        p.today_qty = today;
        p.yesterday_qty = yesterday;
        p
    }

    fn legs(p: &Position, qty: Option<i64>, requested: Option<Offset>) -> Vec<(i64, Offset)> {
        close_legs(p, qty, requested).unwrap()
    }

    #[test]
    fn auto_splits_shfe_today_first() {
        let p = position("SHFE.rb2601", 2, 3);
        assert_eq!(legs(&p, Some(2), None), vec![(2, Offset::CloseToday)]);
        assert_eq!(
            legs(&p, Some(4), None),
            vec![(2, Offset::CloseToday), (2, Offset::CloseYesterday)]
        );
        assert_eq!(
            legs(&p, None, None),
            vec![(2, Offset::CloseToday), (3, Offset::CloseYesterday)]
        );
    }

    #[test]
    fn non_shfe_auto_uses_close() {
        let p = position("DCE.m2601", 2, 3);
        assert_eq!(legs(&p, Some(4), None), vec![(4, Offset::Close)]);
    }

    #[test]
    fn explicit_offsets_validate_quantity() {
        let p = position("SHFE.rb2601", 2, 3);
        assert_eq!(
            legs(&p, Some(2), Some(Offset::CloseToday)),
            vec![(2, Offset::CloseToday)]
        );
        assert_eq!(
            legs(&p, Some(3), Some(Offset::CloseYesterday)),
            vec![(3, Offset::CloseYesterday)]
        );
        assert!(close_legs(&p, Some(3), Some(Offset::CloseToday)).is_err());
        assert!(close_legs(&p, Some(4), Some(Offset::CloseYesterday)).is_err());
        assert!(close_legs(&p, Some(0), None).is_err());
    }

    #[test]
    fn explicit_offsets_reject_non_shfe() {
        let p = position("DCE.m2601", 2, 3);
        assert!(close_legs(&p, None, Some(Offset::CloseToday)).is_err());
        assert!(close_legs(&p, None, Some(Offset::CloseYesterday)).is_err());
    }
}
