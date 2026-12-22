//! 回测服务：数据加载、策略构建、回测执行与报告导出。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use yixin_core::{Bar, InstrumentId, Money, TradingCalendar};
use yixin_data::InstrumentSpecs;
use yixin_engine::{BacktestConfig, BacktestEngine, BacktestResult, ReportMeta, write_html};
use yixin_strategy::Strategy;

use super::strategy::sha256_hex;
use yixin_core::ParamValue;
use yixin_scope_app::config::AppConfig;
use yixin_scope_app::dto::{BacktestRequest, BacktestSummary, SessionRequest, StrategyRef};
use yixin_scope_app::error::{AppError, AppResult};
use yixin_scope_app::modules::StrategyFactoryRegistry;
use yixin_scope_app::paths::AppPaths;
use yixin_scope_app::services::DataService;
use yixin_scope_app::strategy_params;

use crate::strategy_factory::default_registry;

/* ------------------------------ 回测 ------------------------------ */

pub struct BacktestService {
    paths: AppPaths,
    specs: Arc<InstrumentSpecs>,
    config: AppConfig,
    calendar: TradingCalendar,
    /// 策略工厂注册表：按 [`StrategyRef::kind`] 分发构建。
    registry: Arc<StrategyFactoryRegistry>,
}

impl BacktestService {
    pub fn new(paths: AppPaths, specs: Arc<InstrumentSpecs>, config: AppConfig) -> Self {
        let calendar =
            yixin_scope_app::config::load_calendar(paths.calendar_file()).unwrap_or_default();
        Self::with_calendar(paths, specs, config, calendar)
    }

    /// 用已加载的日历构造，避免每次回测重复读交易日历文件。
    ///
    /// 默认只挂策略交易模块自己的工厂；壳层装配好完整注册表后可用
    /// [`Self::with_registry`] 覆盖（如外部模块注册的策略）。
    pub fn with_calendar(
        paths: AppPaths,
        specs: Arc<InstrumentSpecs>,
        config: AppConfig,
        calendar: TradingCalendar,
    ) -> Self {
        BacktestService {
            paths,
            specs,
            config,
            calendar,
            registry: Arc::new(default_registry()),
        }
    }

    /// 注入完整策略工厂注册表（壳层在启动时装配）。
    pub fn with_registry(mut self, registry: Arc<StrategyFactoryRegistry>) -> Self {
        self.registry = registry;
        self
    }

    pub fn specs(&self) -> &Arc<InstrumentSpecs> {
        &self.specs
    }

    /// 数据服务：复用本服务已加载的日历与配置，不再重复读盘。
    pub(crate) fn data(&self) -> DataService {
        DataService::with_parts(
            self.paths.clone(),
            self.config.data_root(&self.paths),
            self.specs.clone(),
            self.calendar.clone(),
        )
    }

    /// 回测涉及的合约（含组合策略的多腿），与 [`Self::load_bars`] 口径一致。
    fn instruments_of(req: &BacktestRequest) -> Vec<String> {
        // 组合策略的多腿必须同时加载；调用方漏传 instruments 时自动补齐，避免静默不成交。
        req.all_instruments()
    }

    /// 开工前的数据门禁：缺数据集 / 无 K 线 / 请求起点早于数据起点时直接报错。
    pub fn preflight(&self, req: &BacktestRequest) -> AppResult<()> {
        let instruments = Self::instruments_of(req);
        self.data()
            .ensure_ready(&instruments, &req.period, req.from, req.to)
    }

    pub fn load_bars(&self, req: &BacktestRequest) -> AppResult<Vec<Bar>> {
        self.load_bars_of(&Self::instruments_of(req), &req.period, req.from, req.to)
    }

    /// 会话（模拟盘回放）启动前的数据门禁。
    ///
    /// 只严格校验主合约：自选与已保存实例的合约是自动并入的，
    /// 缺数据集时由 [`Self::load_session_bars`] 跳过并告警，不阻断会话启动。
    pub fn preflight_session(&self, req: &SessionRequest) -> AppResult<()> {
        let primary = req.instrument.trim();
        if primary.is_empty() {
            return Err(AppError::Invalid("会话主合约不能为空".into()));
        }
        self.data()
            .ensure_ready(&[primary.to_string()], &req.period, req.from, req.to)
    }

    /// 会话回放数据：按订阅清单逐合约加载，缺数据集的合约跳过。
    ///
    /// 自选里常常有还没导入数据的合约，严格要求会让整个会话起不来；
    /// 这里只保证能回放的主合约（门禁已单独校验），其余合约能加载就一并回放。
    pub fn load_session_bars(&self, req: &SessionRequest) -> AppResult<Vec<Bar>> {
        let instruments = req.all_instruments();
        let data = self.data();
        let mut all = Vec::new();
        for inst in &instruments {
            match data.bars_for(inst, &req.period, req.from, req.to, None) {
                Ok(mut bars) => all.append(&mut bars),
                Err(e) => tracing::warn!(instrument = %inst, error = %e, "会话回放跳过该合约"),
            }
        }
        if all.is_empty() {
            return Err(AppError::Config(
                "会话回放没有可用 K 线：请先导入主合约数据".into(),
            ));
        }
        all.sort_by(|a, b| {
            a.dt.cmp(&b.dt)
                .then_with(|| a.instrument.cmp(&b.instrument))
        });
        Ok(all)
    }

    fn load_bars_of(
        &self,
        instruments: &[String],
        period: &str,
        from: Option<chrono::NaiveDate>,
        to: Option<chrono::NaiveDate>,
    ) -> AppResult<Vec<Bar>> {
        let data = self.data();
        if instruments.len() == 1 {
            return data.bars_for(&instruments[0], period, from, to, None);
        }
        // 多品种组合：逐合约加载后按时间归并，同一时间戳按合约代码稳定排序保证确定性。
        let mut all = Vec::new();
        for inst in instruments {
            all.extend(data.bars_for(inst, period, from, to, None)?);
        }
        all.sort_by(|a, b| {
            a.dt.cmp(&b.dt)
                .then_with(|| a.instrument.cmp(&b.instrument))
        });
        Ok(all)
    }

    pub fn build_config(&self, req: &BacktestRequest) -> BacktestConfig {
        BacktestConfig {
            initial_balance: Money::from_yuan(
                req.initial_balance.unwrap_or(self.config.initial_balance),
            ),
            slippage_ticks: req.slippage_ticks.unwrap_or(self.config.slippage_ticks),
            // 参与率上限：多合约流动性差异大，全额成交会系统性高估收益。
            max_fill_participation: req
                .max_fill_participation
                .filter(|v| v.is_finite() && *v > 0.0)
                .unwrap_or(0.0),
            // 对锁保证金优惠：NaN/越界按 0（双边足额）处理，比例在引擎侧夹回 0~1。
            margin_discount: req
                .margin_discount
                .filter(|v| v.is_finite() && *v > 0.0)
                .unwrap_or(0.0),
            risk: Some(self.config.backtest_risk()),
            calendar: self.calendar.clone(),
            monte_carlo: req
                .monte_carlo
                .filter(|v| *v)
                .map(|_| yixin_engine::MonteCarloConfig::default()),
            ..BacktestConfig::default()
        }
    }

    /// 构建策略：请求里的参数打底（含文本参数），扫参组合只覆盖数字项。
    pub fn build_strategy(
        &self,
        req: &BacktestRequest,
        overrides: &HashMap<String, f64>,
    ) -> AppResult<Box<dyn Strategy>> {
        let params = strategy_params::merge_numeric(&req.params, overrides);
        self.registry
            .build(&req.strategy, &req.instrument, &params, &self.paths)
    }

    pub fn run(&self, req: &BacktestRequest) -> AppResult<BacktestResult> {
        if req.is_tick() {
            // tick 模式：K 线数据集可能不存在，门禁改为「读到的 tick 非空」。
            return self.run_with_params(req, &HashMap::new());
        }
        // 门禁只在入口做一次：参数优化的每个组合复用同一批数据，不能逐次扫描目录。
        self.preflight(req)?;
        self.run_with_params(req, &HashMap::new())
    }

    /// 带进度回调的回测：回调返回 `false` 即中止。
    ///
    /// 供 GUI 长任务使用——数据加载与门禁路径与 [`Self::run`] 完全一致，
    /// 只是把引擎的进度回调透传出去，便于前端画进度条和取消。
    pub fn run_with_progress(
        &self,
        req: &BacktestRequest,
        progress: &mut dyn FnMut(yixin_engine::Progress) -> bool,
    ) -> AppResult<BacktestResult> {
        if req.is_tick() {
            let ticks = self.load_ticks(req)?;
            let strategy = self.build_strategy(req, &HashMap::new())?;
            let engine = BacktestEngine::new(self.build_config(req), self.specs.clone(), strategy)
                .with_bar_period(&req.period);
            return Ok(engine.run_ticks(&ticks, bar_seconds_of(&req.period), Some(progress))?);
        }
        self.preflight(req)?;
        let bars = self.load_bars(req)?;
        let strategy = self.build_strategy(req, &HashMap::new())?;
        let engine = BacktestEngine::new(self.build_config(req), self.specs.clone(), strategy)
            .with_bar_period(&req.period);
        Ok(engine.run(&bars, Some(progress))?)
    }

    /// 用编辑器里的内容临时回测（M5 一键回测）：源码不落盘、不走注册表。
    ///
    /// 门禁、撮合参数与 [`Self::run_with_progress`] 完全一致，只有策略来源不同；
    /// 编译错误（含行列号）在这里直接返回，前端按语法错误展示。
    pub fn run_source(
        &self,
        req: &BacktestRequest,
        source: &str,
        progress: Option<&mut dyn FnMut(yixin_engine::Progress) -> bool>,
    ) -> AppResult<BacktestResult> {
        let strategy = crate::inline::compile(&req.strategy, source, &req.instrument, &req.params)?;
        if req.is_tick() {
            let ticks = self.load_ticks(req)?;
            let engine = BacktestEngine::new(self.build_config(req), self.specs.clone(), strategy)
                .with_bar_period(&req.period);
            return Ok(engine.run_ticks(&ticks, bar_seconds_of(&req.period), progress)?);
        }
        self.preflight(req)?;
        let bars = self.load_bars(req)?;
        let engine = BacktestEngine::new(self.build_config(req), self.specs.clone(), strategy)
            .with_bar_period(&req.period);
        Ok(engine.run(&bars, progress)?)
    }

    pub fn run_with_params(
        &self,
        req: &BacktestRequest,
        params: &HashMap<String, f64>,
    ) -> AppResult<BacktestResult> {
        if req.is_tick() {
            let ticks = self.load_ticks(req)?;
            return self.run_slice_ticks(req, params, &ticks);
        }
        let bars = self.load_bars(req)?;
        self.run_slice(req, params, &bars)
    }

    /// 在调用方给定的 bar 切片上回测（walk-forward 复用同一份数据，避免重复 IO）。
    pub fn run_slice(
        &self,
        req: &BacktestRequest,
        params: &HashMap<String, f64>,
        bars: &[Bar],
    ) -> AppResult<BacktestResult> {
        let strategy = self.build_strategy(req, params)?;
        let engine = BacktestEngine::new(self.build_config(req), self.specs.clone(), strategy)
            .with_bar_period(&req.period);
        Ok(engine.run(bars, None)?)
    }

    /// 在调用方给定的 tick 切片上回测（walk-forward 复用同一份数据）。
    pub fn run_slice_ticks(
        &self,
        req: &BacktestRequest,
        params: &HashMap<String, f64>,
        ticks: &[yixin_core::Tick],
    ) -> AppResult<BacktestResult> {
        let strategy = self.build_strategy(req, params)?;
        let engine = BacktestEngine::new(self.build_config(req), self.specs.clone(), strategy)
            .with_bar_period(&req.period);
        Ok(engine.run_ticks(ticks, bar_seconds_of(&req.period), None)?)
    }

    /// 读取 tick 回测所需的全部 tick（按交易日 × 合约），按时间归并。
    ///
    /// 数据来自 `data_root/ticks/`（`TickRecorder` 的 Parquet 落盘）。
    /// `from/to` 过滤交易日；请求合约支持产品级前缀（`SHFE.rb` 命中 `rb2601`）。
    pub fn load_ticks(&self, req: &BacktestRequest) -> AppResult<Vec<yixin_core::Tick>> {
        let recorder = yixin_data::TickRecorder::new(self.data().tick_root());
        let stats = recorder
            .stats()
            .map_err(|e| AppError::Config(format!("扫描 tick 目录失败: {e}")))?;
        // 请求合约 → 合约符号（rb / rb2601），与落盘目录名同一口径。
        let wanted: Vec<(String, String)> = Self::instruments_of(req)
            .into_iter()
            .filter_map(|s| s.parse::<InstrumentId>().ok().map(|id| (s, id.to_string())))
            .collect();
        let mut days: Vec<chrono::NaiveDate> = stats
            .iter()
            .filter(|st| {
                wanted.iter().any(|(_, sym)| {
                    st.instrument == *sym || st.instrument.starts_with(sym.as_str())
                })
            })
            .map(|st| st.day)
            .collect();
        days.sort();
        days.dedup();
        // 日期范围过滤。
        days.retain(|d| {
            req.from.map(|f| *d >= f).unwrap_or(true) && req.to.map(|t| *d <= t).unwrap_or(true)
        });
        if days.is_empty() {
            return Err(AppError::Invalid(
                "tick 目录中没有匹配的交易日（检查 from/to 与合约拼写）".into(),
            ));
        }
        let mut all: Vec<yixin_core::Tick> = Vec::new();
        for day in &days {
            // 该交易日内与请求合约（精确或产品前缀）匹配的全部落盘合约目录。
            let matched: Vec<&String> = stats
                .iter()
                .filter(|st| {
                    st.day == *day
                        && wanted.iter().any(|(_, sym)| {
                            st.instrument == *sym || st.instrument.starts_with(sym.as_str())
                        })
                })
                .map(|st| &st.instrument)
                .collect();
            for name in matched {
                let id: InstrumentId = name
                    .parse()
                    .map_err(|_| AppError::Config(format!("合约符号非法: {name}")))?;
                let ticks = recorder
                    .read_day(*day, &id)
                    .map_err(|e| AppError::Config(format!("读取 {} 的 tick 失败: {e}", day)))?;
                all.extend(ticks);
            }
        }
        // 多合约/多天合并后按 (时间, 合约) 稳定排序并去重。
        all.sort_by(|a, b| {
            a.dt.cmp(&b.dt)
                .then_with(|| a.instrument.cmp(&b.instrument))
        });
        all.dedup_by(|a, b| a.dt == b.dt && a.instrument == b.instrument);
        Ok(all)
    }

    /// 组装报告元信息（策略名、参数、回测假设）。
    pub fn report_meta(
        &self,
        req: &BacktestRequest,
        params: &HashMap<String, ParamValue>,
    ) -> AppResult<ReportMeta> {
        // 单腿策略：最小变动价位取主合约，标题与标的名也用主合约。
        let tick_size = req
            .instrument
            .parse::<InstrumentId>()
            .map(|id| self.specs.tick_size(&id))
            .unwrap_or(1.0);
        let display_instrument = req.instrument.clone();
        let mut parameters = Vec::new();
        let mut source_hash = None;
        let strategy = match &req.strategy {
            StrategyRef::SmaCross { fast, slow, lots } => {
                parameters.push(("fast".to_string(), fast.to_string()));
                parameters.push(("slow".to_string(), slow.to_string()));
                parameters.push(("lots".to_string(), lots.to_string()));
                format!("SMA({fast}/{slow})")
            }
            StrategyRef::Breakout { entry, exit, lots } => {
                parameters.push(("entry".to_string(), entry.to_string()));
                parameters.push(("exit".to_string(), exit.to_string()));
                parameters.push(("lots".to_string(), lots.to_string()));
                format!("Breakout({entry}/{exit})")
            }
            StrategyRef::Spread { .. }
            | StrategyRef::SpreadOls { .. }
            | StrategyRef::SpreadFixed { .. } => {
                return Err(AppError::Config("策略端不支持价差策略".into()));
            }
            StrategyRef::Script { name } => {
                let path = self.paths.strategy_file(name);
                let source = std::fs::read_to_string(&path)
                    .map_err(|e| AppError::Config(format!("读取策略 {name} 失败: {e}")))?;
                source_hash = Some(sha256_hex(&source));
                format!("Script({name})")
            }
        };
        let mut overrides: Vec<_> = params.iter().collect();
        overrides.sort_by(|a, b| a.0.cmp(b.0));
        for (k, v) in overrides {
            parameters.push((k.clone(), format!("{v}")));
        }
        let period = match (req.from, req.to) {
            (Some(f), Some(t)) => format!("{f} ~ {t}"),
            (Some(f), None) => format!("{f} 起"),
            (None, Some(t)) => format!("截至 {t}"),
            (None, None) => "全样本".to_string(),
        };
        Ok(ReportMeta {
            title: format!("回测报告 · {display_instrument} · {strategy}"),
            instrument: display_instrument,
            period,
            strategy,
            initial_balance: req.initial_balance.unwrap_or(self.config.initial_balance),
            tick_size,
            parameters,
            assumptions: vec![
                "信号在 T 根收盘产生，成交在下一根 bar 开盘后撮合，不使用未来数据。".into(),
                format!(
                    "市价单按下一根开盘价加减 {} tick 滑点成交；限价单仅在价格穿越时成交。",
                    req.slippage_ticks.unwrap_or(self.config.slippage_ticks)
                ),
                "手续费按合约规格的双边费率收取，平今仓优先。".into(),
                match req.max_fill_participation {
                    Some(p) if p.is_finite() && p > 0.0 => format!(
                        "单根 bar 最多撮合该 bar 成交量的 {:.0}%，超出部分留到后续 bar（双腿流动性差异按此计入）。",
                        p * 100.0
                    ),
                    _ => "单根 bar 全额成交（未启用参与率上限，双腿流动性差异未计入）。".into(),
                },
                "保证金按合约保证金率与最新价逐 bar 盯市。".into(),
                "回测结束时按最后一根收盘价强制平仓。".into(),
                "风控为事前校验，被拒订单不计入成交与绩效。".into(),
            ],
            source_hash,
        })
    }

    /// 跑回测并写出自包含 HTML 报告；`path` 为空时写到 `output/`。
    pub fn export_report(
        &self,
        req: &BacktestRequest,
        path: Option<PathBuf>,
    ) -> AppResult<PathBuf> {
        let result = self.run(req)?;
        let meta = self.report_meta(req, &req.params)?;
        let path = path.unwrap_or_else(|| {
            let safe = req.instrument.replace('.', "_");
            self.paths.output_dir().join(format!(
                "report_{safe}_{}.html",
                chrono::Local::now().format("%Y%m%d_%H%M%S")
            ))
        });
        write_html(&path, &result, &meta)?;
        tracing::info!(path = %path.display(), "回测报告已生成");
        Ok(path)
    }

    pub fn summary(&self, req: &BacktestRequest, result: &BacktestResult) -> BacktestSummary {
        let m = &result.metrics;
        BacktestSummary {
            instrument: req.instrument.clone(),
            period: req.period.clone(),
            bars: result.bars_processed,
            trade_count: result.trades.len(),
            final_equity: m.final_equity,
            total_return_pct: m.total_return_pct,
            max_drawdown_pct: m.max_drawdown_pct,
            sharpe: m.sharpe,
        }
    }
}
/// 把 K 线周期字符串折算成合成 bar 宽度（秒）：`1m`→60、`5m`→300、`1h`→3600、`1d`→86400。
///
/// tick 回测按该宽度在 bar 边界合成 K 线；无法识别的周期退回 1 分钟。
fn bar_seconds_of(period: &str) -> i64 {
    let p = period.trim().to_ascii_lowercase();
    if let Some(n) = p.strip_suffix('m') {
        let m: i64 = n.parse().unwrap_or(1);
        return m.max(1) * 60;
    }
    if let Some(n) = p.strip_suffix('h') {
        let h: i64 = n.parse().unwrap_or(1);
        return h.max(1) * 3600;
    }
    if let Some(n) = p.strip_suffix('d') {
        let d: i64 = n.parse().unwrap_or(1);
        return d.max(1) * 86400;
    }
    60
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;
    use yixin_core::Price;
    use yixin_scope_app::modules::Module;

    #[test]
    fn participation_and_hedge_guards_reach_the_engine() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = AppPaths::new(tmp.path());
        let specs = Arc::new(InstrumentSpecs::new());
        let config = AppConfig::default();
        let mut registry = yixin_scope_app::modules::StrategyFactoryRegistry::new();
        crate::StrategyTradingModule.register(&mut registry);
        let svc = BacktestService::new(paths, specs, config).with_registry(Arc::new(registry));

        let base = BacktestRequest {
            instrument: "SHFE.rb".into(),
            instruments: vec![],
            period: "1d".into(),
            strategy: StrategyRef::SmaCross {
                fast: 5,
                slow: 20,
                lots: 1,
            },
            from: None,
            to: None,
            initial_balance: None,
            slippage_ticks: None,
            max_fill_participation: Some(0.1),
            leg_delay_bars: None,
            leg_delay_slip_ticks: None,
            margin_discount: None,
            params: HashMap::new(),
            tick: None,
            monte_carlo: None,
        };

        // 参与率上限必须传到撮合层，否则回测仍按满量成交。
        let config = svc.build_config(&base);
        assert!((config.max_fill_participation - 0.1).abs() < 1e-12);
        // 0 / NaN 视为不限量，不能把静默的脏值当成"完全不能成交"。
        let unlimited = svc.build_config(&BacktestRequest {
            max_fill_participation: Some(0.0),
            ..base.clone()
        });
        assert_eq!(unlimited.max_fill_participation, 0.0);

        // 对锁保证金优惠：非法值回退 0（双边足额），合法值原样传入。
        let discounted = svc.build_config(&BacktestRequest {
            margin_discount: Some(1.0),
            ..base.clone()
        });
        assert!((discounted.margin_discount - 1.0).abs() < 1e-12);
        let dirty = svc.build_config(&BacktestRequest {
            margin_discount: Some(f64::NAN),
            ..base.clone()
        });
        assert_eq!(dirty.margin_discount, 0.0);
    }

    #[test]
    fn tick_mode_loads_ticks_and_runs_backtest() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = AppPaths::new(tmp.path());
        let specs = Arc::new(InstrumentSpecs::new());
        let data = DataService::new(paths.clone(), &AppConfig::default(), specs.clone());

        // 写两天 tick 落盘（CTP 口径：volume 为当日累计），1 分钟 1 根。
        let mut rec = yixin_data::TickRecorder::new(data.tick_root());
        let mk_tick = |day: NaiveDate, sec: i64, last: i64, cum: i64| {
            let dt = day.and_hms_opt(9, 0, 0).unwrap() + chrono::Duration::seconds(sec);
            yixin_core::Tick {
                instrument: "SHFE.rb2601".parse().unwrap(),
                trading_day: day,
                dt,
                last: Price(last),
                open: Price(3000),
                high: Price(last.max(3000)),
                low: Price(last.min(3000)),
                pre_close: Price(3000),
                volume: cum,
                open_interest: 1000,
                bid1: None,
                ask1: None,
                limit_up: None,
                limit_down: None,
                bids: vec![],
                asks: vec![],
            }
        };
        let day1 = NaiveDate::from_ymd_opt(2026, 11, 12).unwrap();
        let day2 = NaiveDate::from_ymd_opt(2026, 11, 13).unwrap();
        for i in 0..5i64 {
            rec.push(mk_tick(day1, i * 60, 3000 + i * 2, (i + 1) * 100));
            rec.push(mk_tick(day2, i * 60, 3010 + i, (i + 1) * 100));
        }
        rec.flush().unwrap();

        let svc = BacktestService::new(paths.clone(), specs, AppConfig::default());
        let req = BacktestRequest {
            instrument: "SHFE.rb2601".into(),
            instruments: vec![],
            period: "1m".into(),
            strategy: StrategyRef::SmaCross {
                fast: 2,
                slow: 3,
                lots: 1,
            },
            from: None,
            to: None,
            initial_balance: None,
            slippage_ticks: None,
            max_fill_participation: None,
            leg_delay_bars: None,
            leg_delay_slip_ticks: None,
            margin_discount: None,
            params: HashMap::new(),
            tick: Some(true),
            monte_carlo: None,
        };

        // load_ticks：两天合并、按时间归并。
        let ticks = svc.load_ticks(&req).unwrap();
        assert_eq!(ticks.len(), 10);
        assert!(ticks.windows(2).all(|w| w[1].dt >= w[0].dt));
        // from/to 过滤交易日。
        let mut filtered = req.clone();
        filtered.from = Some(day2);
        assert_eq!(svc.load_ticks(&filtered).unwrap().len(), 5);
        // 产品级前缀（SHFE.rb）也能命中 rb2601。
        let mut product = req.clone();
        product.instrument = "SHFE.rb".into();
        assert_eq!(svc.load_ticks(&product).unwrap().len(), 10);

        // tick 通道端到端：30 个 tick → 5 根合成 bar，SmaCross 3 根窗口不产生信号。
        let r = svc.run(&req).unwrap();
        assert_eq!(r.bars_processed, 10);
        assert!(r.trades.is_empty(), "3 根 bar 不足以产生信号");

        // 参数优化走 tick 通道：单轴网格 + 敏感性输出。
        let opt = crate::services::optimization::OptimizationService::new(BacktestService::new(
            paths,
            Arc::new(InstrumentSpecs::new()),
            AppConfig::default(),
        ));
        let grid = yixin_engine::ParamGrid::new().axis("fast", vec![2.0]);
        let ores = opt
            .run(&yixin_scope_app::dto::OptimizeRequest {
                base: req.clone(),
                grid,
                split: None,
                folds: None,
                mode: Some("random".into()),
                samples: Some(4),
                seed: Some(42),
                population_size: None,
                generations: None,
                crossover_rate: None,
                mutation_rate: None,
            })
            .unwrap();
        assert_eq!(
            ores.results.len(),
            4,
            "随机搜索按 samples 采样（单值轴固定取值）"
        );
        assert!(ores.sensitivity.is_some(), "随机搜索同样输出敏感性分析");
    }
}
