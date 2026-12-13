// 唐奇安通道突破（脚本策略模板）
// 收盘突破前 N 根最高价做多，跌破前 M 根最低价离场；空头对称。
let params = #{
    instrument: "SHFE.rb",
    entry: 20,
    exit: 10,
    lots: 1
};

fn on_init(ctx) {
    subscribe(ctx, params.instrument);
    log(ctx, "donchian_breakout 已启动");
}

fn on_bar(ctx, bar) {
    let entry = param(ctx, "entry").to_int();
    let exit_p = param(ctx, "exit").to_int();
    let lots = param(ctx, "lots").to_int();
    if entry <= 0 || exit_p <= 0 {
        return;
    }

    // 多取一根，用「不含当根」的通道判断突破，避免未来函数。
    let width = if entry > exit_p { entry + 1 } else { exit_p + 1 };
    let highs = high_series(ctx, width);
    let lows = low_series(ctx, width);
    if highs.len() < width || lows.len() < width {
        return;
    }
    let prev_highs = [];
    for i in 0..(highs.len() - 1) {
        prev_highs.push(highs[i]);
    }
    let prev_lows = [];
    for i in 0..(lows.len() - 1) {
        prev_lows.push(lows[i]);
    }

    let upper = ind_highest(prev_highs, entry);
    let lower = ind_lowest(prev_lows, entry);
    let exit_low = ind_lowest(prev_lows, exit_p);
    let exit_high = ind_highest(prev_highs, exit_p);
    if upper != upper || lower != lower {
        return;
    }

    let close = bar.close;
    let pos = position(ctx, params.instrument);
    if pos.long == 0 && pos.short == 0 {
        if close > upper {
            log(ctx, "突破上轨 " + upper + "，开多");
            buy(ctx, params.instrument, lots);
        } else if close < lower {
            log(ctx, "跌破下轨 " + lower + "，开空");
            sell(ctx, params.instrument, lots);
        }
    } else if pos.long > 0 && close < exit_low {
        sell_close(ctx, params.instrument, pos.long);
    } else if pos.short > 0 && close > exit_high {
        buy_close(ctx, params.instrument, pos.short);
    }
}
