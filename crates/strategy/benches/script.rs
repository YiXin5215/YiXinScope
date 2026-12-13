//! Rhai 脚本策略的性能基准。
//!
//! 场景按「3 合约 × 5000 bar × 2 实例」组织，与方案 M1-5 的口径一致：
//! - `construct`：真实构造路径（引擎注册 + AST 编译）的耗时；
//! - `on_bar` / `on_tick`：两个实例分别吃 3 个合约的行情；
//! - 末尾的分解报告单独计量「引擎构建」与「AST 编译」，用来判断是否需要
//!   引入引擎/编译缓存（编译占比 < 15% 时不做缓存）。
//!
//! 运行：`cargo bench -p yixin-strategy --bench script`

use std::collections::HashMap;
use std::time::{Duration, Instant};

use chrono::{NaiveDate, NaiveDateTime};
use criterion::{BatchSize, Criterion};
use yixin_core::{Account, Bar, InstrumentId, Money, ParamValue, Price, Tick};
use yixin_strategy::{ScriptStrategy, Strategy, StrategyCtx, script_engine};

/// 直接复用随应用发布的双均线模板，避免基准脚本与实际脚本行为脱节。
const SCRIPT: &str = include_str!("../../../strategies/sma_cross.rhai");

const INSTRUMENTS: [&str; 3] = ["SHFE.rb2601", "SHFE.hc2601", "DCE.i2601"];
const BARS_PER_INSTRUMENT: usize = 5000;
const INSTANCES: usize = 2;

fn params() -> HashMap<String, ParamValue> {
    let mut p = HashMap::new();
    p.insert("fast".to_string(), ParamValue::Number(5.0));
    p.insert("slow".to_string(), ParamValue::Number(20.0));
    p.insert("lots".to_string(), ParamValue::Number(1.0));
    p
}

/// 生成行情：分钟线按自然日推进，跨日后时间继续（基准只关心回调开销）。
fn bars() -> Vec<Bar> {
    let day = NaiveDate::from_ymd_opt(2026, 11, 19).unwrap();
    let mut out = Vec::with_capacity(INSTRUMENTS.len() * BARS_PER_INSTRUMENT);
    for (i, sym) in INSTRUMENTS.iter().enumerate() {
        let id: InstrumentId = sym.parse().unwrap();
        for k in 0..BARS_PER_INSTRUMENT {
            let dt: NaiveDateTime =
                day.and_hms_opt(9, 0, 0).unwrap() + chrono::Duration::minutes(k as i64);
            // 略带波动的价格，避免指标恒等导致分支恒定。
            let drift = ((k as i64 * 7 + i as i64 * 13) % 40) - 20;
            let px = Price(3000 + i as i64 * 500 + drift);
            out.push(Bar::new(
                id.clone(),
                day,
                dt,
                px,
                Price(px.0 + 3),
                Price(px.0 - 3),
                Price(px.0 + 1),
                100 + (k as i64 % 50),
                1000,
            ));
        }
    }
    out
}

fn ticks() -> Vec<Tick> {
    let day = NaiveDate::from_ymd_opt(2026, 11, 19).unwrap();
    let mut out = Vec::with_capacity(INSTRUMENTS.len() * BARS_PER_INSTRUMENT);
    for (i, sym) in INSTRUMENTS.iter().enumerate() {
        let id: InstrumentId = sym.parse().unwrap();
        for k in 0..BARS_PER_INSTRUMENT {
            let dt = day.and_hms_opt(9, 0, 0).unwrap() + chrono::Duration::seconds(k as i64 * 3);
            let px = 3000 + i as i64 * 500 + (k as i64 % 20);
            out.push(Tick {
                instrument: id.clone(),
                trading_day: day,
                dt,
                last: Price(px),
                open: Price(px),
                high: Price(px),
                low: Price(px),
                pre_close: Price(px),
                volume: (k as i64 + 1) * 10,
                open_interest: 1000,
                bid1: Some(Price(px - 1)),
                ask1: Some(Price(px + 1)),
                limit_up: None,
                limit_down: None,
                bids: Vec::new(),
                asks: Vec::new(),
            });
        }
    }
    out
}

fn strategies() -> Vec<ScriptStrategy> {
    (0..INSTANCES)
        .map(|i| ScriptStrategy::new(format!("bench-{i}"), SCRIPT, params()).expect("脚本编译成功"))
        .collect()
}

fn ctx() -> StrategyCtx {
    StrategyCtx::new()
}

fn bench_construct(c: &mut Criterion) {
    c.bench_function("script/construct", |b| {
        b.iter(|| ScriptStrategy::new("bench", SCRIPT, params()).expect("脚本编译成功"));
    });
}

fn bench_on_bar(c: &mut Criterion) {
    let data = bars();
    c.bench_function("script/on_bar (3x5000 bars, 2 instances)", |b| {
        b.iter_batched(
            || {
                let mut list = strategies();
                let mut ctx = ctx();
                for s in &mut list {
                    s.on_init(&mut ctx).expect("初始化成功");
                }
                (list, ctx)
            },
            |(mut list, mut ctx)| {
                for bar in &data {
                    for s in &mut list {
                        s.on_bar(&mut ctx, bar).expect("on_bar 成功");
                    }
                    // 引擎每根 bar 都会取走委托，基准保持一致以免内存无界增长。
                    let _ = ctx.drain_orders();
                }
            },
            BatchSize::LargeInput,
        );
    });
}

fn bench_on_tick(c: &mut Criterion) {
    let data = ticks();
    c.bench_function("script/on_tick (3x5000 ticks, 2 instances)", |b| {
        b.iter_batched(
            || {
                let mut list = strategies();
                let mut ctx = ctx();
                for s in &mut list {
                    s.on_init(&mut ctx).expect("初始化成功");
                }
                let account = Account::new(Money::ZERO);
                (list, ctx, account)
            },
            |(mut list, mut ctx, account)| {
                for tick in &data {
                    ctx.begin_tick(tick, &[], account);
                    for s in &mut list {
                        s.on_tick(&mut ctx, tick).expect("on_tick 成功");
                    }
                }
            },
            BatchSize::LargeInput,
        );
    });
}

/// 分解报告：引擎构建 vs AST 编译 vs 端到端构造。
fn report_breakdown() {
    const ROUNDS: u32 = 20;

    let mut engine = Duration::ZERO;
    let mut compile = Duration::ZERO;
    let mut total = Duration::ZERO;
    for _ in 0..ROUNDS {
        let started = Instant::now();
        let e = script_engine();
        engine += started.elapsed();

        let started = Instant::now();
        let _ast = e.compile(SCRIPT).expect("脚本编译成功");
        compile += started.elapsed();

        let started = Instant::now();
        let strategy = ScriptStrategy::new("bench", SCRIPT, params()).expect("脚本编译成功");
        total += started.elapsed();
        drop(strategy);
    }

    let pct = |part: Duration| part.as_secs_f64() / total.as_secs_f64() * 100.0;
    println!(
        "构造耗时分解（{ROUNDS} 次均值）：引擎构建 {:.3}ms（{:.1}%），AST 编译 {:.3}ms（{:.1}%），端到端 {:.3}ms",
        engine.as_secs_f64() * 1000.0 / ROUNDS as f64,
        pct(engine),
        compile.as_secs_f64() * 1000.0 / ROUNDS as f64,
        pct(compile),
        total.as_secs_f64() * 1000.0 / ROUNDS as f64,
    );
    if pct(compile) < 15.0 {
        println!("AST 编译占比 < 15%，按方案不做编译缓存。");
    }
}

fn main() {
    report_breakdown();
    let mut c = Criterion::default().configure_from_args();
    bench_construct(&mut c);
    bench_on_bar(&mut c);
    bench_on_tick(&mut c);
    c.final_summary();
}
