// RSI 超卖做多 + ATR 过滤（脚本策略模板）
let params = #{
    instrument: "SHFE.rb",
    period: 14,
    atr_period: 14,
    oversold: 30.0,
    overbought: 70.0,
    lots: 1
};

fn on_init(ctx) {
    subscribe(ctx, params.instrument);
    log(ctx, "rsi_atr 已启动");
}

fn on_bar(ctx, bar) {
    let n = param(ctx, "period").to_int();
    let closes = close_series(ctx, n + 2);
    if closes.len() < n + 2 {
        return;
    }
    let rsi = ind_rsi(closes, n);
    let atr = ind_atr(ctx, param(ctx, "atr_period").to_int());
    if rsi != rsi || atr != atr || atr <= 0.0 {
        return; // NaN 或波动为零：不做
    }

    let pos = position(ctx, params.instrument);
    if rsi < param(ctx, "oversold") && pos.long == 0 && pos.short == 0 {
        log(ctx, `RSI=${rsi} 超卖，买入`);
        buy(ctx, params.instrument, param(ctx, "lots").to_int());
    } else if rsi > param(ctx, "overbought") && pos.long > 0 {
        log(ctx, `RSI=${rsi} 超买，平多`);
        sell_close(ctx, params.instrument, pos.long);
    }
}
