// 布林带均值回归（脚本策略模板）
// 收盘跌破下轨且 RSI 超卖做多，回到中轨平仓；上轨 + 超买对称做空。
let params = #{
    instrument: "SHFE.rb",
    period: 20,
    k: 2.0,
    rsi_period: 14,
    oversold: 30.0,
    overbought: 70.0,
    lots: 1
};

fn on_init(ctx) {
    subscribe(ctx, params.instrument);
    log(ctx, "boll_reversion 已启动");
}

fn on_bar(ctx, bar) {
    let period = param(ctx, "period").to_int();
    let k = param(ctx, "k");
    let rsi_period = param(ctx, "rsi_period").to_int();
    let lots = param(ctx, "lots").to_int();
    if period <= 1 || rsi_period <= 1 || k <= 0.0 {
        return;
    }

    let need = if period > rsi_period { period + 1 } else { rsi_period + 1 };
    let closes = close_series(ctx, need);
    if closes.len() < need {
        return;
    }
    let boll = ind_boll(closes, period, k);
    let rsi = ind_rsi(closes, rsi_period);
    if rsi != rsi || boll.lower != boll.lower {
        return;
    }

    let close = bar.close;
    let pos = position(ctx, params.instrument);
    if pos.long == 0 && pos.short == 0 {
        if close < boll.lower && rsi < param(ctx, "oversold") {
            log(ctx, "跌破下轨且 RSI 超卖，做多");
            buy(ctx, params.instrument, lots);
        } else if close > boll.upper && rsi > param(ctx, "overbought") {
            log(ctx, "突破上轨且 RSI 超买，做空");
            sell(ctx, params.instrument, lots);
        }
    } else if pos.long > 0 && close >= boll.mid {
        sell_close(ctx, params.instrument, pos.long);
    } else if pos.short > 0 && close <= boll.mid {
        buy_close(ctx, params.instrument, pos.short);
    }
}
