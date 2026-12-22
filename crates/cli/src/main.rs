//! 命令行入口：无 UI 也能完成「数据 → 回测 → 优化 → 策略管理 → 回放」全链路。

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand};
use tracing_subscriber::EnvFilter;
use yixin_core::ParamValue;
use yixin_data::InstrumentSpecs;
use yixin_engine::{CompareOptions, ParamGrid};
use yixin_scope_app::{
    AppConfig, AppPaths, BacktestRequest, DataService, OptimizeRequest, Product, SessionRequest,
    StrategyRef,
};
use yixin_scope_mod_strategy_trading::{
    BacktestService, EquivalenceRecord, OptimizationService, ReplayService, StrategyService,
};

#[derive(Debug, Parser)]
#[command(
    name = "yixin-scope",
    version,
    about = "YiXinScope · Rust 期货量化工具（数据/回测/优化/策略/回放）"
)]
struct Cli {
    /// 工作区根目录（含 config/data/strategies）。
    #[arg(long, global = true)]
    root: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// 生成确定性模拟日线，写入 data/bars。
    Synth {
        #[arg(long, default_value = "SHFE.rb")]
        instrument: String,
        #[arg(long, default_value = "1d")]
        period: String,
        #[arg(long, default_value_t = 500)]
        bars: usize,
        #[arg(long)]
        start: Option<String>,
        #[arg(long, default_value_t = 20260101)]
        seed: u64,
    },
    /// 导入 CSV 行情。
    Import {
        #[arg(long)]
        instrument: String,
        #[arg(long, default_value = "1d")]
        period: String,
        #[arg(long)]
        csv: PathBuf,
    },
    /// 跑一次回测。
    Backtest {
        #[command(flatten)]
        market: MarketArgs,
        #[command(flatten)]
        strategy: StrategyArgs,
        /// 输出完整结果（逐 bar 权益 + 成交）。
        #[arg(long)]
        full: bool,
        /// 输出机器可读 JSON（默认仅指标；与 --full 同用时输出完整结果），不附加人类可读行。
        #[arg(long)]
        json: bool,
        /// 同时导出 HTML 报告（可选自定义路径）。
        #[arg(long, num_args = 0..=1, default_missing_value = "")]
        report: Option<String>,
    },
    /// 导出回测 HTML 报告。
    Report {
        #[command(flatten)]
        market: MarketArgs,
        #[command(flatten)]
        strategy: StrategyArgs,
        /// 输出路径，默认 `output/report_<合约>_<时间>.html`。
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// 脚本与原生策略的成交等价性对比（转换护栏）。
    Compare {
        #[command(flatten)]
        market: MarketArgs,
        /// 参考脚本名（`strategies/<name>.rhai`）。
        #[arg(long)]
        script: String,
        /// 原生策略：`sma` / `breakout`。
        #[arg(long, default_value = "sma")]
        native: String,
        #[arg(long, default_value_t = 5)]
        fast: usize,
        #[arg(long, default_value_t = 20)]
        slow: usize,
        #[arg(long, default_value_t = 1)]
        lots: i64,
        #[arg(long, default_value_t = 20)]
        entry: usize,
        #[arg(long, default_value_t = 10)]
        exit: usize,
        /// 成交价容差（tick）。
        #[arg(long, default_value_t = 1.0)]
        price_ticks: f64,
        /// 只对比，不写入「通过」记录。
        #[arg(long)]
        no_record: bool,
        /// 输出 JSON 报告。
        #[arg(long)]
        json: bool,
    },
    /// 检查数据集质量。
    Quality {
        #[arg(long)]
        instrument: Option<String>,
        #[arg(long, default_value = "1d")]
        period: String,
    },
    /// 参数网格 / 随机 / 遗传优化。
    Optimize {
        #[command(flatten)]
        market: MarketArgs,
        #[arg(long, default_value = "sma")]
        strategy: String,
        #[arg(long, default_value_t = 1)]
        lots: i64,
        /// 突破策略入场通道周期。
        #[arg(long, default_value_t = 20)]
        entry: usize,
        /// 突破策略离场通道周期。
        #[arg(long, default_value_t = 10)]
        exit: usize,
        /// 双均线快线候选值，逗号分隔，如 `5,10,20`。
        #[arg(long, default_value = "5,10")]
        fast: String,
        /// 双均线慢线（或突破离场）候选值，逗号分隔。
        #[arg(long, default_value = "20,60")]
        slow: String,
        /// 自定义参数轴，可重复：`--grid fast=5,10 --grid threshold=0.5`。
        #[arg(long = "grid", value_name = "NAME=V1,V2")]
        grid: Vec<String>,
        /// 搜索方式：`grid` / `random` / `ga`。
        #[arg(long, default_value = "grid")]
        mode: String,
        /// 随机 / 遗传搜索的采样次数。
        #[arg(long)]
        samples: Option<usize>,
        /// 随机 / 遗传搜索的随机种子（保证可复现）。
        #[arg(long)]
        seed: Option<u64>,
        /// 遗传算法种群规模。
        #[arg(long)]
        population_size: Option<usize>,
        /// 遗传算法迭代代数。
        #[arg(long)]
        generations: Option<usize>,
        /// 遗传算法交叉概率（0~1）。
        #[arg(long)]
        crossover_rate: Option<f64>,
        /// 遗传算法变异概率（0~1）。
        #[arg(long)]
        mutation_rate: Option<f64>,
        /// 样本内比例（0~1），设置后启用 walk-forward。
        #[arg(long)]
        split: Option<f64>,
        /// 只看前 N 名。
        #[arg(long, default_value_t = 10)]
        top: usize,
        /// 输出完整 JSON（含敏感性分析）。
        #[arg(long)]
        json: bool,
    },
    /// 数据管理（不带子命令时列出数据集）。
    Data {
        #[command(subcommand)]
        action: Option<DataCommand>,
    },
    /// 策略脚本管理（不带子命令时列出脚本）。
    Strategies {
        #[command(subcommand)]
        action: Option<StrategyCommand>,
    },
    /// 生成模拟回放计划（bar 或 tick），校验数据与流速。
    Replay {
        #[arg(long)]
        instrument: Option<String>,
        /// 一并回放的自选合约（逗号分隔，含主合约）。
        #[arg(long, value_delimiter = ',')]
        instruments: Vec<String>,
        #[arg(long, default_value = "1d")]
        period: String,
        #[arg(long)]
        from: Option<String>,
        #[arg(long)]
        to: Option<String>,
        /// 回放间隔毫秒（bar 默认 60，tick 默认 100）。
        #[arg(long)]
        interval_ms: Option<u64>,
        /// 改用 tick 库回放。
        #[arg(long)]
        tick: bool,
    },
    /// 多账户配置概览（不带子命令等同 `status`）。
    Accounts {
        #[command(subcommand)]
        action: Option<AccountsCommand>,
    },
    /// 会话冒烟：解析账户启动参数并校验前置/凭据，不连接柜台。
    Session {
        #[command(subcommand)]
        action: SessionCommand,
    },
}

#[derive(Debug, Subcommand)]
enum AccountsCommand {
    /// 列出账户的启用状态、前置、录制选择与风控口径。
    Status {
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
enum SessionCommand {
    /// 校验指定账户能否启动会话（配置级冒烟，不连接柜台）。
    Connect {
        #[arg(long)]
        account: String,
        /// 驱动周期，仅回显（实盘会话由界面/配置决定）。
        #[arg(long, default_value = "1m")]
        period: String,
        #[arg(long)]
        json: bool,
    },
}

/// 回测 / 优化共用的行情与撮合参数。
#[derive(Debug, Args)]
struct MarketArgs {
    /// 合约代码；缺省用配置里的 default_instrument。
    #[arg(long)]
    instrument: Option<String>,
    /// 多品种组合回测的合约列表（逗号分隔，含 `--instrument`）。留空则单合约。
    #[arg(long, value_delimiter = ',')]
    instruments: Vec<String>,
    #[arg(long, default_value = "1d")]
    period: String,
    #[arg(long)]
    from: Option<String>,
    #[arg(long)]
    to: Option<String>,
    #[arg(long)]
    initial_balance: Option<f64>,
    /// 市价单滑点（tick），覆盖配置。
    #[arg(long)]
    slippage_ticks: Option<i64>,
    /// 单 bar 最大成交参与率（0~1），超过部分顺延。
    #[arg(long)]
    max_fill_participation: Option<f64>,
    /// 保证金优惠比例（0~1）。
    #[arg(long)]
    margin_discount: Option<f64>,
    /// 策略参数覆盖，可重复：`--param fast=8`。
    #[arg(long = "param", value_name = "KEY=VALUE")]
    params: Vec<String>,
    /// 用 tick 数据驱动回测（需先有 tick 落盘）。
    #[arg(long)]
    tick: bool,
    /// 追加蒙特卡洛鲁棒性检验。
    #[arg(long)]
    monte_carlo: bool,
}

impl MarketArgs {
    fn to_request(
        &self,
        default_instrument: &str,
        strategy: StrategyRef,
    ) -> Result<BacktestRequest> {
        Ok(BacktestRequest {
            instrument: self
                .instrument
                .clone()
                .unwrap_or_else(|| default_instrument.to_string()),
            instruments: self.instruments.clone(),
            period: self.period.clone(),
            strategy,
            from: self.from.as_deref().map(parse_date).transpose()?,
            to: self.to.as_deref().map(parse_date).transpose()?,
            initial_balance: self.initial_balance,
            slippage_ticks: self.slippage_ticks,
            max_fill_participation: self.max_fill_participation,
            leg_delay_bars: None,
            leg_delay_slip_ticks: None,
            margin_discount: self.margin_discount,
            params: parse_params(&self.params)?,
            tick: if self.tick { Some(true) } else { None },
            monte_carlo: if self.monte_carlo { Some(true) } else { None },
        })
    }
}

/// 单合约策略选择参数。
#[derive(Debug, Args)]
struct StrategyArgs {
    /// `sma`、`breakout` 或 `script:<名称>`。
    #[arg(long, default_value = "sma")]
    strategy: String,
    #[arg(long, default_value_t = 5)]
    fast: usize,
    #[arg(long, default_value_t = 20)]
    slow: usize,
    #[arg(long, default_value_t = 1)]
    lots: i64,
    /// 突破策略入场通道周期（`--strategy breakout`）。
    #[arg(long, default_value_t = 20)]
    entry: usize,
    /// 突破策略离场通道周期。
    #[arg(long, default_value_t = 10)]
    exit: usize,
}

impl StrategyArgs {
    fn to_ref(&self) -> Result<StrategyRef> {
        parse_strategy(
            &self.strategy,
            self.fast,
            self.slow,
            self.lots,
            self.entry,
            self.exit,
        )
    }
}

#[derive(Debug, Subcommand)]
enum DataCommand {
    /// 从在线源拉取历史行情并落盘。
    Fetch {
        #[arg(long)]
        instrument: String,
        #[arg(long, default_value = "1d")]
        period: String,
        /// `sina` / `eastmoney` / `auto`。
        #[arg(long, default_value = "auto")]
        source: String,
        #[arg(long)]
        from: Option<String>,
        #[arg(long)]
        to: Option<String>,
    },
    /// 用新浪行情把已有 1m/1d 数据集补齐到最新。
    Update {
        /// 合约代码；与 `--all` 二选一，缺省用配置里的 default_instrument。
        #[arg(long)]
        instrument: Option<String>,
        #[arg(long, default_value = "1d")]
        period: String,
        /// 更新全部已落盘的 1m/1d 数据集。
        #[arg(long)]
        all: bool,
    },
    /// 拉取东财合约清单。
    Contracts {
        #[arg(long, default_value = "SHFE")]
        exchange: String,
        /// 按品种代码前缀过滤（大小写不敏感）。
        #[arg(long, default_value = "")]
        product: String,
    },
    /// 查看 tick 采集统计；指定合约时输出最近 N 条明细。
    Ticks {
        #[arg(long)]
        instrument: Option<String>,
        #[arg(long)]
        from: Option<String>,
        #[arg(long)]
        to: Option<String>,
        /// 明细条数；0 表示全部。
        #[arg(long, default_value_t = 5)]
        limit: usize,
    },
    /// 数据就绪度预检（回测 / 模拟盘开工前）。
    Readiness {
        #[arg(long)]
        instrument: Option<String>,
        #[arg(long, default_value = "1d")]
        period: String,
        #[arg(long)]
        from: Option<String>,
        #[arg(long)]
        to: Option<String>,
    },
    /// 删除整个数据集或按交易日区间删除。
    Delete {
        #[arg(long)]
        instrument: String,
        #[arg(long, default_value = "1d")]
        period: String,
        #[arg(long)]
        from: Option<String>,
        #[arg(long)]
        to: Option<String>,
        /// 真正执行删除；不加时按区间只做影响统计。
        #[arg(long)]
        yes: bool,
    },
    /// 清空行情数据库（默认仅预览，`--yes` 才真正删除）。
    Clear {
        /// 清理范围：`all` / `bars` / `ticks`。
        #[arg(long, default_value = "all")]
        scope: String,
        #[arg(long)]
        yes: bool,
    },
    /// 导出数据集为 CSV / Parquet。
    Export {
        #[arg(long)]
        instrument: String,
        #[arg(long, default_value = "1d")]
        period: String,
        /// `csv` 或 `parquet`。
        #[arg(long, default_value = "csv")]
        format: String,
        #[arg(long)]
        from: Option<String>,
        #[arg(long)]
        to: Option<String>,
        /// 输出路径，缺省写入 `output/`。
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// 整库质量巡检（单个数据集损坏不中断）。
    Validate {
        /// 最多校验前 N 个数据集。
        #[arg(long)]
        limit: Option<usize>,
    },
    /// 区间数据审计：1m 质量体检 + tick 覆盖率，可疑数据只标记不删除。
    Audit {
        #[arg(long)]
        from: Option<String>,
        #[arg(long)]
        to: Option<String>,
        /// 清理上次审计标记的可疑区间（默认仅预览，配 `--yes` 才删除）。
        #[arg(long)]
        clean: bool,
        /// 与 `--clean` 配合：真正执行删除。
        #[arg(long)]
        yes: bool,
    },
    /// 数据集详情：覆盖、缺口、文件与占用空间。
    Info,
    /// 清理非 1m/1d 的历史周期目录。
    CleanupLegacy,
}

#[derive(Debug, Subcommand)]
enum StrategyCommand {
    /// 打印策略源码。
    Show { name: String },
    /// 打印脚本 `params` 的默认值。
    Defaults { name: String },
    /// 保存脚本（写入工作副本并生成历史版本）；`--file -` 从标准输入读取。
    Save {
        name: String,
        #[arg(long)]
        file: PathBuf,
    },
    /// 列出历史版本。
    Versions { name: String },
    /// 打印某个历史版本的源码。
    Version {
        name: String,
        #[arg(long)]
        version: u64,
    },
    /// 回滚到某个历史版本（会生成一个新版本）。
    Rollback {
        name: String,
        #[arg(long)]
        version: u64,
    },
}

/// 命令执行上下文：按需构造各服务，避免所有命令共用一份实例。
struct Ctx {
    paths: AppPaths,
    config: AppConfig,
    specs: Arc<InstrumentSpecs>,
}

impl Ctx {
    fn data(&self) -> DataService {
        DataService::new(self.paths.clone(), &self.config, self.specs.clone())
    }

    fn backtest(&self) -> BacktestService {
        BacktestService::new(self.paths.clone(), self.specs.clone(), self.config.clone())
    }

    fn replay(&self) -> ReplayService {
        ReplayService::new(self.backtest())
    }

    fn strategies(&self) -> StrategyService {
        StrategyService::new(self.paths.clone())
    }

    fn default_instrument(&self) -> String {
        self.config.default_instrument.clone()
    }
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_target(false)
        .init();

    let cli = Cli::parse();
    let paths = match cli.root {
        Some(root) => AppPaths::new(root).with_product(Product::Scope),
        None => AppPaths::discover().with_product(Product::Scope),
    };
    paths.ensure_dirs().context("创建工作区目录失败")?;
    tracing::info!(root = %paths.root().display(), "工作区已就绪");

    let config_path = paths.config_file("app.toml");
    let config = AppConfig::load_or_default(&config_path).with_context(|| {
        format!(
            "读取配置失败（{}）：请修正该文件后重试",
            config_path.display()
        )
    })?;
    let specs = Arc::new(
        InstrumentSpecs::load_or_builtin(paths.config_file("instruments.toml"))
            .context("读取合约规格失败")?,
    );
    let ctx = Ctx {
        paths,
        config,
        specs,
    };

    match cli.command {
        Command::Synth {
            instrument,
            period,
            bars,
            start,
            seed,
        } => {
            let start = start.as_deref().map(parse_date).transpose()?;
            let info = ctx
                .data()
                .generate_daily(&instrument, &period, bars, start, seed)?;
            print_json(&info)
        }
        Command::Import {
            instrument,
            period,
            csv,
        } => {
            let info = ctx.data().import_csv(&instrument, &period, &csv)?;
            print_json(&info)
        }
        Command::Backtest {
            market,
            strategy,
            full,
            json,
            report,
        } => {
            let req = market.to_request(&ctx.default_instrument(), strategy.to_ref()?)?;
            let svc = ctx.backtest();
            let result = svc.run(&req)?;
            if json {
                // 统一输出契约：{ schema_version, data }；data 为指标或完整结果。
                let data = if full {
                    serde_json::to_value(&result)?
                } else {
                    serde_json::to_value(&result.metrics)?
                };
                print_json(&serde_json::json!({ "schema_version": 1, "data": data }))?;
            } else if full {
                print_json(&result)?;
            } else {
                print_json(&result.metrics)?;
                println!("成交笔数: {}", result.trades.len());
                println!("拒单记录: {}", result.risk_rejects.len());
                if let Some(mc) = &result.monte_carlo {
                    println!(
                        "蒙特卡洛: {} 次 / 块长 {} / 破产概率 {:.1}% / 终值 P5={:.0} P50={:.0} P95={:.0} / 回撤 P50={:.1}%",
                        mc.samples,
                        mc.block_len,
                        mc.ruin_probability * 100.0,
                        mc.terminal_p5,
                        mc.terminal_p50,
                        mc.terminal_p95,
                        mc.max_drawdown_p50,
                    );
                }
            }
            if let Some(path) = report {
                let path = if path.is_empty() {
                    None
                } else {
                    Some(PathBuf::from(path))
                };
                let out = svc.export_report(&req, path)?;
                println!("报告已写入: {}", out.display());
            }
            Ok(())
        }
        Command::Report {
            market,
            strategy,
            out,
        } => {
            let req = market.to_request(&ctx.default_instrument(), strategy.to_ref()?)?;
            let path = ctx.backtest().export_report(&req, out)?;
            println!("报告已写入: {}", path.display());
            Ok(())
        }
        Command::Compare {
            market,
            script,
            native,
            fast,
            slow,
            lots,
            entry,
            exit,
            price_ticks,
            no_record,
            json,
        } => {
            let native_ref = parse_strategy(&native, fast, slow, lots, entry, exit)?;
            if matches!(native_ref, StrategyRef::Script { .. }) {
                bail!("--native 必须是原生策略（sma / breakout），收到 {native}");
            }
            let svc = ctx.backtest();
            let script_req = market.to_request(
                &ctx.default_instrument(),
                StrategyRef::Script {
                    name: script.clone(),
                },
            )?;
            let native_req = market.to_request(&ctx.default_instrument(), native_ref.clone())?;
            let script_run = svc.run(&script_req)?;
            let native_run = svc.run(&native_req)?;
            // 时间窗按驱动周期换算：日内周期 ±1 根 bar，日线退化为 ±1 天。
            let bar_seconds = yixin_core::timeframe::period_minutes(&market.period)
                .map(|m| m * 60)
                .unwrap_or(86_400);
            let report = yixin_engine::compare_trades(
                &script_run.trades,
                &native_run.trades,
                CompareOptions {
                    bar_seconds,
                    price_ticks,
                },
            );
            if json {
                print_json(&report)?;
            } else {
                println!(
                    "对比口径：时间窗 ±1 bar（{bar_seconds}s）/ 价格容差 {price_ticks} tick / 数据 {} 根",
                    script_run.bars_processed
                );
                println!(
                    "脚本成交 {} 笔 → 折算 {} 笔",
                    report.script_fills, report.script_legs
                );
                println!(
                    "原生成交 {} 笔 → 折算 {} 笔",
                    report.native_fills, report.native_legs
                );
                println!(
                    "已对齐 {} 笔，不一致 {} 处",
                    report.matched,
                    report.mismatches.len()
                );
                for m in report.mismatches.iter().take(10) {
                    println!("- {}：{}", m.reason, describe_mismatch(m));
                }
                if report.mismatches.len() > 10 {
                    println!("  …另有 {} 处未列出", report.mismatches.len() - 10);
                }
            }
            if !report.equivalent() {
                bail!(
                    "脚本 {script} 与原生 {native} 不等价：{} 处不一致",
                    report.mismatches.len()
                );
            }
            if !no_record {
                let kind =
                    yixin_scope_mod_strategy_trading::native_kind(&native_ref).unwrap_or_default();
                yixin_scope_mod_strategy_trading::record(
                    &ctx.paths,
                    EquivalenceRecord {
                        native: kind.to_string(),
                        script: script.clone(),
                        passed_at: chrono::Local::now().to_rfc3339(),
                        bars: script_run.bars_processed,
                        price_ticks,
                        matched: report.matched,
                    },
                )?;
                println!("结论：等价，已记录 {kind} 的对比通过时间（可作为实盘准入依据）");
            } else {
                println!("结论：等价（--no-record，未写入通过记录）");
            }
            Ok(())
        }
        Command::Quality { instrument, period } => {
            let instrument = instrument.unwrap_or_else(|| ctx.default_instrument());
            let report = ctx.data().quality(&instrument, &period)?;
            print_json(&report)?;
            if report.ok {
                println!(
                    "检查通过：{} 行 / {} 个交易日，{} 个警告",
                    report.rows,
                    report.trading_days,
                    report.warning_count()
                );
            } else {
                println!(
                    "发现错误：{} 个错误 / {} 个警告",
                    report.error_count(),
                    report.warning_count()
                );
            }
            Ok(())
        }
        Command::Optimize {
            market,
            strategy,
            lots,
            entry,
            exit,
            fast,
            slow,
            grid,
            mode,
            samples,
            seed,
            population_size,
            generations,
            crossover_rate,
            mutation_rate,
            split,
            top,
            json,
        } => {
            if market.monte_carlo {
                eprintln!("提示：参数优化不启用蒙特卡洛，已忽略 --monte-carlo");
            }
            let base = market.to_request(
                &ctx.default_instrument(),
                parse_strategy(&strategy, 5, 20, lots, entry, exit)?,
            )?;
            let grid = build_grid(&strategy, &fast, &slow, &grid)?;
            let req = OptimizeRequest {
                base,
                grid,
                split,
                folds: None,
                mode: Some(mode),
                samples,
                seed,
                population_size,
                generations,
                crossover_rate,
                mutation_rate,
            };
            let response = OptimizationService::new(ctx.backtest()).run(&req)?;
            if json {
                print_json(&response)?;
                return Ok(());
            }
            println!(
                "组合 {}，耗时 {}ms，成功 {}{}",
                response.combos,
                response.elapsed_ms,
                response.results.len(),
                if split.is_some() {
                    "（walk-forward：按样本外评分）"
                } else {
                    ""
                }
            );
            let fmt_opt = |v: Option<f64>| match v {
                Some(x) => format!("{x:.2}"),
                None => "—".to_string(),
            };
            for (i, r) in response.results.iter().take(top).enumerate() {
                let mut params: Vec<_> = r.params.iter().collect();
                params.sort_by(|a, b| a.0.cmp(b.0));
                let params = params
                    .iter()
                    .map(|(k, v)| format!("{k}={}", fmt_param(**v)))
                    .collect::<Vec<_>>()
                    .join(" ");
                let oos = r
                    .oos_metrics
                    .as_ref()
                    .map(|m| {
                        format!(
                            " | 样本外收益={:>7.2}% 回撤={:>7.2}% 卡玛={}",
                            m.total_return_pct,
                            m.max_drawdown_pct,
                            fmt_opt(m.calmar)
                        )
                    })
                    .unwrap_or_default();
                println!(
                    "#{:>2} {:<32} 样本内收益={:>8.2}% 回撤={:>7.2}% 夏普={} 卡玛={}{}",
                    i + 1,
                    params,
                    r.metrics.total_return_pct,
                    r.metrics.max_drawdown_pct,
                    fmt_opt(r.metrics.sharpe),
                    fmt_opt(r.metrics.calmar),
                    oos
                );
            }
            if let Some(sensitivity) = &response.sensitivity {
                println!("参数敏感性:");
                for axis in sensitivity {
                    println!("  {}", axis.param);
                    for p in &axis.points {
                        println!(
                            "    {:>10.4} → best={:>8.3} mean={:>8.3} std={:>8.3} (n={})",
                            p.value, p.best, p.mean, p.std, p.count
                        );
                    }
                }
            }
            Ok(())
        }
        Command::Data { action } => cmd_data(&ctx, action),
        Command::Strategies { action } => cmd_strategies(&ctx, action),
        Command::Replay {
            instrument,
            instruments,
            period,
            from,
            to,
            interval_ms,
            tick,
        } => {
            let req = SessionRequest {
                instrument: instrument.unwrap_or_else(|| ctx.default_instrument()),
                instruments,
                period,
                from: from.as_deref().map(parse_date).transpose()?,
                to: to.as_deref().map(parse_date).transpose()?,
                initial_balance: None,
                slippage_ticks: None,
            };
            let svc = ctx.replay();
            if tick {
                let plan = svc.plan_ticks(&req, interval_ms)?;
                let dataset = plan
                    .ticks
                    .first()
                    .map(|t| t.instrument.to_string())
                    .unwrap_or_else(|| req.instrument.clone());
                let mut instruments = plan
                    .ticks
                    .iter()
                    .map(|t| t.instrument.to_string())
                    .collect::<Vec<_>>();
                instruments.sort();
                instruments.dedup();
                print_json(&serde_json::json!({
                    "dataset": dataset,
                    "mode": "tick",
                    "rows": plan.ticks.len(),
                    "interval_ms": plan.interval_ms,
                    "first": plan.ticks.first().map(|t| t.dt.to_string()),
                    "last": plan.ticks.last().map(|t| t.dt.to_string()),
                    "instruments": instruments,
                }))
            } else {
                let plan = svc.plan(&req, interval_ms)?;
                let dataset = plan
                    .bars
                    .first()
                    .map(|b| b.instrument.to_string())
                    .unwrap_or_else(|| req.instrument.clone());
                let mut instruments = plan
                    .bars
                    .iter()
                    .map(|b| b.instrument.to_string())
                    .collect::<Vec<_>>();
                instruments.sort();
                instruments.dedup();
                print_json(&serde_json::json!({
                    "dataset": dataset,
                    "mode": "bar",
                    "rows": plan.bars.len(),
                    "interval_ms": plan.interval_ms,
                    "first": plan.bars.first().map(|b| b.dt.to_string()),
                    "last": plan.bars.last().map(|b| b.dt.to_string()),
                    "instruments": instruments,
                }))
            }
        }
        Command::Accounts { action } => cmd_accounts(&ctx, action),
        Command::Session { action } => match action {
            SessionCommand::Connect {
                account,
                period,
                json,
            } => cmd_session_connect(&ctx, &account, &period, json),
        },
    }
}

/// 多账户概览：只读配置，不连接柜台；`--json` 供脚本/CI 断言。
fn cmd_accounts(ctx: &Ctx, action: Option<AccountsCommand>) -> Result<()> {
    let json = matches!(action, Some(AccountsCommand::Status { json: true }));
    let cfg = &ctx.config;
    // 默认账户口径与壳层一致：显式配置优先，否则取第一个启用账户。
    let default_name = cfg.multi_account.default_account.clone().or_else(|| {
        cfg.accounts
            .iter()
            .find(|a| a.enabled)
            .map(|a| a.name.clone())
    });
    if json {
        let rows = cfg
            .accounts
            .iter()
            .map(|acc| {
                let risk = cfg.live_risk_for(Some(&acc.name));
                serde_json::json!({
                    "name": acc.name,
                    "enabled": acc.enabled,
                    "broker_id": acc.broker_id,
                    "user_id": acc.user_id,
                    "md_front": acc.md_front,
                    "td_front": acc.td_front,
                    "production_mode": acc.production_mode,
                    "record_market_data": acc.record_market_data,
                    "color": acc.color,
                    "risk_override": acc.risk.is_some(),
                    "max_daily_loss": risk.max_daily_loss,
                })
            })
            .collect::<Vec<_>>();
        return print_json(&serde_json::json!({
            "multi_account": {
                "enabled": cfg.multi_account.enabled,
                "default_account": default_name,
                "md_credential_account": cfg.multi_account.md_credential_account,
                "stale_quote_secs": cfg.multi_account.stale_quote_secs,
                "stale_action": cfg.multi_account.stale_action,
                "tick_queue": cfg.multi_account.tick_queue,
            },
            "accounts": rows,
        }));
    }
    if cfg.accounts.is_empty() {
        println!("未配置任何账户（config/app.toml 的 [[accounts]]）");
        return Ok(());
    }
    for acc in &cfg.accounts {
        println!(
            "{} {:<10} {:<4} 录制:{} {} 风控:{:<4} md={} td={}",
            if default_name.as_deref() == Some(acc.name.as_str()) {
                "*"
            } else {
                " "
            },
            acc.name,
            if acc.enabled { "启用" } else { "停用" },
            if acc.record_market_data { "开" } else { "关" },
            if acc.production_mode {
                "实盘"
            } else {
                "仿真"
            },
            if acc.risk.is_some() {
                "覆盖"
            } else {
                "继承"
            },
            or_dash(&acc.md_front),
            or_dash(&acc.td_front),
        );
    }
    println!(
        "\n多账户: {} | 默认账户: {} | 行情凭据: {}",
        if cfg.multi_account.enabled {
            "启用"
        } else {
            "关闭"
        },
        default_name.as_deref().unwrap_or("未设置"),
        cfg.multi_account
            .md_credential_account
            .as_deref()
            .unwrap_or("自动（组内首个）"),
    );
    println!(
        "断流判定: {}s → {} | 每账户行情队列: {}",
        cfg.multi_account.stale_quote_secs,
        match cfg.multi_account.stale_action() {
            yixin_scope_app::config::StaleAction::Alert => "仅告警",
            yixin_scope_app::config::StaleAction::BlockOpen => "禁止开仓",
            yixin_scope_app::config::StaleAction::Halt => "熔断会话",
        },
        cfg.multi_account.tick_queue,
    );
    Ok(())
}

/// 会话冒烟：校验账户是否具备启动条件（凭据/前置），不建立柜台连接。
fn cmd_session_connect(ctx: &Ctx, account: &str, period: &str, json: bool) -> Result<()> {
    let cfg = &ctx.config;
    let acc = cfg
        .accounts
        .iter()
        .find(|a| a.name == account)
        .with_context(|| {
            let mut names = cfg
                .accounts
                .iter()
                .map(|a| a.name.as_str())
                .collect::<Vec<_>>();
            if names.is_empty() {
                format!("账户 {account} 不存在：配置里没有任何 [[accounts]]")
            } else {
                names.sort();
                format!("账户 {account} 不存在；已配置：{}", names.join(", "))
            }
        })?;
    let risk = cfg.live_risk_for(Some(account));
    let mut missing = Vec::new();
    if acc.broker_id.trim().is_empty() {
        missing.push("broker_id");
    }
    if acc.user_id.trim().is_empty() {
        missing.push("user_id");
    }
    if acc.effective_password().is_empty() {
        missing.push("password 或 password_env");
    }
    if acc.md_front.trim().is_empty() {
        missing.push("md_front");
    }
    if acc.td_front.trim().is_empty() {
        missing.push("td_front");
    }
    if json {
        print_json(&serde_json::json!({
            "account": acc.name,
            "enabled": acc.enabled,
            "period": period,
            "broker_id": acc.broker_id,
            "user_id": acc.user_id,
            "md_front": acc.md_front,
            "td_front": acc.td_front,
            "production_mode": acc.production_mode,
            "record_market_data": acc.record_market_data,
            "risk_override": acc.risk.is_some(),
            "max_daily_loss": risk.max_daily_loss,
            "missing": missing,
        }))?;
    } else {
        println!(
            "账户 {}（{}） 柜台 broker_id={} user_id={}",
            acc.name,
            if acc.enabled { "启用" } else { "禁用" },
            or_dash(&acc.broker_id),
            or_dash(&acc.user_id),
        );
        println!(
            "  前置: md={} td={} | 录制行情: {} | 实盘前置: {}",
            or_dash(&acc.md_front),
            or_dash(&acc.td_front),
            if acc.record_market_data { "开" } else { "关" },
            if acc.production_mode { "是" } else { "否" },
        );
        println!(
            "  风控: {}（单日亏损上限 {:.0} 元） | 驱动周期: {period}",
            if acc.risk.is_some() {
                "账户覆盖"
            } else {
                "继承全局"
            },
            risk.max_daily_loss,
        );
    }
    if !acc.enabled {
        bail!("账户 {account} 已禁用（accounts.enabled = false），不会参与行情分组与交易");
    }
    if !missing.is_empty() {
        bail!("账户 {account} 配置不完整，缺少：{}", missing.join("、"));
    }
    println!("冒烟通过：配置完整，可参与共享行情分组；本命令不建立柜台连接。");
    Ok(())
}

fn or_dash(value: &str) -> &str {
    if value.trim().is_empty() {
        "—"
    } else {
        value
    }
}

fn cmd_data(ctx: &Ctx, action: Option<DataCommand>) -> Result<()> {
    let svc = ctx.data();
    match action {
        None => {
            for dataset in svc.datasets()? {
                println!("{dataset}");
            }
            Ok(())
        }
        Some(DataCommand::Fetch {
            instrument,
            period,
            source,
            from,
            to,
        }) => {
            let info = svc.import_history(
                &instrument,
                &period,
                &source,
                from.as_deref().map(parse_date).transpose()?,
                to.as_deref().map(parse_date).transpose()?,
            )?;
            print_json(&info)
        }
        Some(DataCommand::Update {
            instrument,
            period,
            all,
        }) => {
            if all {
                let mut updated = Vec::new();
                let mut failed = Vec::new();
                for dataset in svc.datasets()? {
                    let Some((instrument, period)) = dataset.split_once('/') else {
                        continue;
                    };
                    if period != "1m" && period != "1d" {
                        continue;
                    }
                    match svc.update_from_sina(instrument, period) {
                        Ok(info) => updated.push(info),
                        Err(e) => failed.push(serde_json::json!({
                            "dataset": dataset,
                            "error": e.to_string(),
                        })),
                    }
                }
                print_json(&serde_json::json!({
                    "updated": updated,
                    "failed": failed,
                }))
            } else {
                let instrument = instrument.unwrap_or_else(|| ctx.default_instrument());
                let info = svc.update_from_sina(&instrument, &period)?;
                print_json(&info)
            }
        }
        Some(DataCommand::Contracts { exchange, product }) => {
            let rows = svc.list_contracts(&exchange, &product)?;
            print_json(&rows)
        }
        Some(DataCommand::Ticks {
            instrument,
            from,
            to,
            limit,
        }) => match instrument {
            None => print_json(&svc.tick_overview()?),
            Some(instrument) => {
                let ticks = svc.query_ticks(
                    &instrument,
                    from.as_deref().map(parse_date).transpose()?,
                    to.as_deref().map(parse_date).transpose()?,
                    if limit == 0 { None } else { Some(limit) },
                )?;
                print_json(&ticks)
            }
        },
        Some(DataCommand::Readiness {
            instrument,
            period,
            from,
            to,
        }) => {
            let instrument = instrument.unwrap_or_else(|| ctx.default_instrument());
            let report = svc.readiness(
                &instrument,
                &period,
                from.as_deref().map(parse_date).transpose()?,
                to.as_deref().map(parse_date).transpose()?,
            )?;
            print_json(&report)?;
            println!("就绪度: {}", report.level);
            Ok(())
        }
        Some(DataCommand::Delete {
            instrument,
            period,
            from,
            to,
            yes,
        }) => {
            let from = from.as_deref().map(parse_date).transpose()?;
            let to = to.as_deref().map(parse_date).transpose()?;
            if from.is_none() && to.is_none() {
                if !yes {
                    bail!("将删除整个数据集 {instrument}/{period}，请加 --yes 确认");
                }
                let report = svc.delete_dataset(&instrument, &period)?;
                print_json(&serde_json::json!({
                    "dry_run": false,
                    "report": report,
                }))
            } else {
                let report = svc.delete_range(&instrument, &period, from, to, !yes)?;
                print_json(&serde_json::json!({
                    "dry_run": !yes,
                    "report": report,
                }))
            }
        }
        Some(DataCommand::Clear { scope, yes }) => {
            let report = svc.clear_data(&scope, !yes)?;
            print_json(&report)?;
            if report.dry_run {
                println!("预览模式：加 --yes 才会真正删除");
            }
            Ok(())
        }
        Some(DataCommand::Export {
            instrument,
            period,
            format,
            from,
            to,
            out,
        }) => {
            let report = svc.export_dataset(
                &instrument,
                &period,
                &format,
                from.as_deref().map(parse_date).transpose()?,
                to.as_deref().map(parse_date).transpose()?,
                out.as_deref(),
            )?;
            print_json(&report)
        }
        Some(DataCommand::Validate { limit }) => {
            let report = svc.validate_store_all(limit)?;
            print_json(&report)?;
            println!(
                "巡检完成：{} 个数据集，{} 个错误 / {} 个警告，跳过 {} 个",
                report.checked, report.errors, report.warnings, report.skipped
            );
            Ok(())
        }
        Some(DataCommand::Audit {
            from,
            to,
            clean,
            yes,
        }) => {
            if clean {
                let report = svc.audit_clean(!yes)?;
                print_json(&report)?;
                if report.dry_run {
                    println!(
                        "预览模式：确认上面 {} 个数据集共 {} 根 K 线后将删除，加 --yes 才会真正执行",
                        report.datasets, report.bars_removed
                    );
                }
                return Ok(());
            }
            let report = svc.audit(
                from.as_deref().map(parse_date).transpose()?,
                to.as_deref().map(parse_date).transpose()?,
            )?;
            print_json(&report)?;
            println!(
                "审计 {} 个数据集（跳过 {}），可疑 {} 个",
                report.scanned,
                report.skipped,
                report.suspects.len()
            );
            for row in &report.coverage {
                println!(
                    "  {:<16} bar {} 日 / tick {} 日 / 有 bar 无 tick {} 日 / 无 bar 有 tick {} 日 / 两者皆无 {} 日",
                    row.instrument,
                    row.bar_days,
                    row.tick_days,
                    row.bar_without_tick,
                    row.tick_without_bar.len(),
                    row.empty_days.len()
                );
            }
            for message in &report.messages {
                println!("{message}");
            }
            Ok(())
        }
        Some(DataCommand::Info) => print_json(&svc.dataset_infos()?),
        Some(DataCommand::CleanupLegacy) => {
            let removed = svc.cleanup_legacy_periods()?;
            print_json(&removed)
        }
    }
}

fn cmd_strategies(ctx: &Ctx, action: Option<StrategyCommand>) -> Result<()> {
    let svc = ctx.strategies();
    match action {
        None => {
            for info in svc.list()? {
                println!("{:<24} {:>6} bytes  {}", info.name, info.bytes, info.path);
            }
            Ok(())
        }
        Some(StrategyCommand::Show { name }) => {
            print!("{}", svc.source(&name)?);
            Ok(())
        }
        Some(StrategyCommand::Defaults { name }) => print_json(&svc.param_defaults(&name)?),
        Some(StrategyCommand::Save { name, file }) => {
            let source = read_source(&file)?;
            print_json(&svc.save(&name, &source)?)
        }
        Some(StrategyCommand::Versions { name }) => print_json(&svc.list_versions(&name)?),
        Some(StrategyCommand::Version { name, version }) => {
            print!("{}", svc.read_version(&name, version)?);
            Ok(())
        }
        Some(StrategyCommand::Rollback { name, version }) => {
            print_json(&svc.rollback(&name, version)?)
        }
    }
}

fn build_grid(strategy: &str, fast: &str, slow: &str, grids: &[String]) -> Result<ParamGrid> {
    let mut grid = ParamGrid::new();
    if !grids.is_empty() {
        for spec in grids {
            let (name, values) = parse_axis(spec)?;
            grid.push_axis(name, values);
        }
        return Ok(grid);
    }
    match strategy {
        "sma" => {
            grid.push_axis("fast", parse_list(fast)?);
            grid.push_axis("slow", parse_list(slow)?);
        }
        "breakout" => {
            grid.push_axis("entry", parse_list(fast)?);
            grid.push_axis("exit", parse_list(slow)?);
        }
        _ => {}
    }
    Ok(grid)
}

fn read_source(file: &Path) -> Result<String> {
    if file == Path::new("-") {
        let mut buf = String::new();
        std::io::stdin()
            .read_to_string(&mut buf)
            .context("读取标准输入失败")?;
        Ok(buf)
    } else {
        std::fs::read_to_string(file).with_context(|| format!("读取文件失败: {}", file.display()))
    }
}

fn print_json<T: serde::Serialize>(value: &T) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

/// 一行成交摘要：把不一致的双方并排说清楚（时间/合约/方向/开平/数量/价格）。
fn describe_mismatch(m: &yixin_engine::Mismatch) -> String {
    fn leg(tag: &str, l: &yixin_engine::TradeLeg) -> String {
        format!(
            "{tag} {} {} {} {} {} 手 @{:.0}t",
            l.ts.format("%Y-%m-%d %H:%M:%S"),
            l.instrument,
            l.direction,
            l.offset,
            l.qty,
            l.price_ticks
        )
        .replace("  ", " ")
    }
    match (&m.script, &m.native) {
        (Some(a), Some(b)) => format!("{} / {}", leg("脚本", a), leg("原生", b)),
        (Some(a), None) => leg("脚本", a),
        (None, Some(b)) => leg("原生", b),
        (None, None) => String::new(),
    }
}

fn parse_strategy(
    raw: &str,
    fast: usize,
    slow: usize,
    lots: i64,
    entry: usize,
    exit: usize,
) -> Result<StrategyRef> {
    if let Some(name) = raw.strip_prefix("script:") {
        if name.is_empty() {
            bail!("script: 后面需要策略名");
        }
        return Ok(StrategyRef::Script {
            name: name.to_string(),
        });
    }
    match raw {
        "sma" => Ok(StrategyRef::SmaCross { fast, slow, lots }),
        "breakout" => Ok(StrategyRef::Breakout { entry, exit, lots }),
        other => bail!("未知策略 {other}，可用：sma、breakout 或 script:<名称>"),
    }
}

/// 解析 `--param KEY=VALUE`：能解析成数字的按数字，其余按文本透传给脚本。
fn parse_params(raw: &[String]) -> Result<HashMap<String, ParamValue>> {
    let mut out = HashMap::new();
    for item in raw {
        let (key, value) = item
            .split_once('=')
            .with_context(|| format!("参数应为 KEY=VALUE，收到 {item}"))?;
        let key = key.trim();
        if key.is_empty() {
            bail!("参数名不能为空: {item}");
        }
        let value = value.trim();
        let parsed = match value.parse::<f64>() {
            Ok(v) => ParamValue::Number(v),
            Err(_) => ParamValue::Text(value.to_string()),
        };
        out.insert(key.to_string(), parsed);
    }
    Ok(out)
}

fn parse_axis(raw: &str) -> Result<(String, Vec<f64>)> {
    let (name, values) = raw
        .split_once('=')
        .with_context(|| format!("--grid 应为 NAME=V1,V2，收到 {raw}"))?;
    let name = name.trim();
    if name.is_empty() {
        bail!("参数轴名称不能为空: {raw}");
    }
    let values = parse_list(values)?;
    if values.is_empty() {
        bail!("参数轴 {name} 没有候选值");
    }
    Ok((name.to_string(), values))
}

fn parse_date(raw: &str) -> Result<chrono::NaiveDate> {
    chrono::NaiveDate::parse_from_str(raw, "%Y-%m-%d")
        .with_context(|| format!("日期格式应为 YYYY-MM-DD，收到 {raw}"))
}

/// 参数展示：整数去掉小数位，其余保留 4 位，避免优化结果里出现
/// `fast=3.4467479637579395` 这类噪声。
fn fmt_param(value: f64) -> String {
    if value.fract().abs() < 1e-9 {
        format!("{value:.0}")
    } else {
        format!("{value:.4}")
    }
}

fn parse_list(raw: &str) -> Result<Vec<f64>> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            s.parse::<f64>()
                .with_context(|| format!("不是合法数字: {s}"))
        })
        .collect()
}
