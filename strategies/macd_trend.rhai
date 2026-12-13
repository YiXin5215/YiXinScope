// MACD 趋势跟随（脚本策略模板）
// DIF 上穿 DEA 且柱状图为正时做多；下穿时平多并反手做空。
let params = #{
    instrument: "SHFE.rb",
    fast: 12,
    slow: 26,
    signal: 9,
    lots: 1
};

fn on_init(ctx) {
    subscribe(ctx, params.instrument);
    log(ctx, "macd_trend 已启动");
}

fn on_bar(ctx, bar) {
    let fast = param(ctx, "fast").to_int();
    let slow = param(ctx, "slow").to_int();
    let signal = param(ctx, "signal").to_int();
    let lots = param(ctx, "lots").to_int();
    if fast <= 0 || slow <= fast || signal <= 0 {
        return;
    }

    // 需要足够长度才能同时算出「当根」和「上一根」的 MACD。
    let need = slow + signal + 1;
    let closes = close_series(ctx, need);
    if closes.len() < need {
        return;
    }
    let prev = [];
    for i in 0..(closes.len() - 1) {
        prev.push(closes[i]);
    }
    let now = ind_macd(closes, fast, slow, signal);
    let before = ind_macd(prev, fast, slow, signal);
    let now_dif = now.dif;
    let now_dea = now.dea;
    let prev_dif = before.dif;
    let prev_dea = before.dea;
    if now_dif != now_dif || now_dea != now_dea || prev_dif != prev_dif || prev_dea != prev_dea {
        return;
    }

    let pos = position(ctx, params.instrument);
    let cross_up = prev_dif <= prev_dea && now_dif > now_dea;
    let cross_down = prev_dif >= prev_dea && now_dif < now_dea;

    if cross_up && pos.short > 0 {
        buy_close(ctx, params.instrument, pos.short);
    }
    if cross_up && pos.long == 0 {
        log(ctx, "MACD 金叉 DIF=" + now_dif);
        buy(ctx, params.instrument, lots);
    } else if cross_down {
        if pos.long > 0 {
            sell_close(ctx, params.instrument, pos.long);
        }
        if pos.short == 0 {
            log(ctx, "MACD 死叉 DIF=" + now_dif);
            sell(ctx, params.instrument, lots);
        }
    }
}
