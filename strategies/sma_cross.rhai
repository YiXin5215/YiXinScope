// 双均线交叉（脚本策略模板）
// 参数可在回测/优化时覆盖：params 会被外部参数合并进来。
let params = #{
    instrument: "SHFE.rb",
    fast: 5,
    slow: 20,
    lots: 1
};

fn on_init(ctx) {
    subscribe(ctx, params.instrument);
    set_var(ctx, "状态", "就绪");
    log(ctx, "sma_cross 已启动");
}

fn on_bar(ctx, bar) {
    let fast = param(ctx, "fast").to_int();
    let slow = param(ctx, "slow").to_int();
    let lots = param(ctx, "lots").to_int();
    if fast <= 0 || slow <= fast {
        return;
    }

    // 多取一根用于计算「上一根 bar 的均线」，避免用未来数据。
    let closes = close_series(ctx, slow + 2);
    if closes.len() < slow + 2 {
        return;
    }
    let prev = [];
    for i in 0..(closes.len() - 1) {
        prev.push(closes[i]);
    }

    let fast_now = ind_sma(closes, fast);
    let slow_now = ind_sma(closes, slow);
    let fast_prev = ind_sma(prev, fast);
    let slow_prev = ind_sma(prev, slow);
    if fast_now != fast_now || slow_now != slow_now || fast_prev != fast_prev || slow_prev != slow_prev {
        return; // NaN：数据不足
    }

    let pos = position(ctx, params.instrument);
    let cross_up = fast_prev <= slow_prev && fast_now > slow_now;
    let cross_down = fast_prev >= slow_prev && fast_now < slow_now;

    // 运行变量：实例面板只读展示，不参与调参
    set_var(ctx, "快线", fast_now);
    set_var(ctx, "慢线", slow_now);
    set_var(ctx, "信号", if cross_up { "金叉" } else if cross_down { "死叉" } else { "无" });
    set_var(ctx, "持仓", pos.long - pos.short);

    if cross_up && pos.long == 0 {
        if pos.short > 0 {
            buy_close(ctx, params.instrument, pos.short);
        }
        buy(ctx, params.instrument, lots);
    } else if cross_down && pos.long > 0 {
        sell_close(ctx, params.instrument, pos.long);
    }
}
