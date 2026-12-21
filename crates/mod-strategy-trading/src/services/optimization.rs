//! 参数优化：网格搜索、随机搜索与 walk-forward。

use yixin_core::{Bar, Tick};
use yixin_engine::{
    AxisSensitivity, BacktestResult, GaConfig, Metrics, OptResult, run_genetic, run_genetic_opt,
    run_grid, run_grid_opt, run_random, run_random_opt, sensitivity,
};

use super::backtest::BacktestService;
use yixin_scope_app::dto::{OptimizeRequest, OptimizeResponse};
use yixin_scope_app::error::{AppError, AppResult};

/* ------------------------------ 参数优化 ------------------------------ */

pub struct OptimizationService {
    backtest: BacktestService,
}

/// 优化用的数据切片：K 线或 tick，只加载一次、逐组合复用。
enum OptData {
    Bars(Vec<Bar>),
    Ticks(Vec<Tick>),
}

impl OptimizationService {
    pub fn new(backtest: BacktestService) -> Self {
        OptimizationService { backtest }
    }

    pub fn run(&self, req: &OptimizeRequest) -> AppResult<OptimizeResponse> {
        let started = std::time::Instant::now();
        let mode = req.mode.as_deref().unwrap_or("grid").to_ascii_lowercase();
        if !matches!(mode.as_str(), "grid" | "random" | "ga") {
            return Err(AppError::Invalid(format!(
                "不支持的优化方式: {mode}（可选 grid / random / ga）"
            )));
        }
        let samples = req.samples.unwrap_or(128).clamp(1, 20_000);
        let seed = req.seed.unwrap_or(42);
        let ga_config = GaConfig {
            population_size: req.population_size.unwrap_or(32).clamp(2, 1_000),
            generations: req.generations.unwrap_or(10).clamp(1, 500),
            crossover_rate: req.crossover_rate.unwrap_or(0.8),
            mutation_rate: req.mutation_rate.unwrap_or(0.1),
            seed,
            ..GaConfig::default()
        };
        // 优化只关心绩效指标：关闭蒙特卡洛，避免每个组合都做上千次重采样。
        let mut base = req.base.clone();
        base.monte_carlo = None;
        // 数据只加载一次：网格/随机里的每个组合复用同一份数据。
        // tick 模式没有 K 线数据集，跳过 K 线门禁，改为在读取后判空。
        let data = if base.is_tick() {
            let ticks = self.backtest.load_ticks(&base)?;
            if ticks.is_empty() {
                return Err(AppError::Invalid("没有可回测的 tick 数据".into()));
            }
            OptData::Ticks(ticks)
        } else {
            self.backtest.preflight(&base)?;
            OptData::Bars(self.backtest.load_bars(&base)?)
        };
        let combos = match mode.as_str() {
            "random" => samples,
            "ga" => ga_config.population_size * ga_config.generations,
            _ => req.grid.len(),
        };
        let svc = &self.backtest;
        let results: Vec<OptResult> = match (data, req.split, mode.as_str()) {
            (OptData::Bars(bars), Some(split), m) => {
                if !(0.05..=0.95).contains(&split) {
                    return Err(AppError::Invalid(format!(
                        "split 需在 0.05~0.95 之间，当前 {split}"
                    )));
                }
                if bars.len() < 10 {
                    return Err(AppError::Invalid("walk-forward 至少需要 10 根 bar".into()));
                }
                let cut = ((bars.len() as f64 * split).round() as usize).clamp(1, bars.len() - 1);
                let (in_sample, out_sample) = bars.split_at(cut);
                tracing::info!(
                    cut,
                    total = bars.len(),
                    split,
                    mode = m,
                    "启用 walk-forward：样本内 {} 根 / 样本外 {} 根",
                    in_sample.len(),
                    out_sample.len()
                );
                let run = |params: &std::collections::HashMap<String, f64>| {
                    let is_res = svc
                        .run_slice(&base, params, in_sample)
                        .map_err(|e| yixin_engine::EngineError::Internal(e.to_string()))?;
                    let oos_res = svc
                        .run_slice(&base, params, out_sample)
                        .map_err(|e| yixin_engine::EngineError::Internal(e.to_string()))?;
                    Ok(OptResult {
                        params: params.clone(),
                        metrics: is_res.metrics,
                        oos_metrics: Some(oos_res.metrics),
                        folds: Vec::new(),
                    })
                };
                match m {
                    "random" => run_random_opt(&req.grid, samples, seed, run),
                    "ga" => run_genetic_opt(&req.grid, ga_config, run),
                    _ => run_grid_opt(&req.grid, run),
                }
            }
            (OptData::Ticks(ticks), Some(split), m) => {
                if !(0.05..=0.95).contains(&split) {
                    return Err(AppError::Invalid(format!(
                        "split 需在 0.05~0.95 之间，当前 {split}"
                    )));
                }
                if ticks.len() < 10 {
                    return Err(AppError::Invalid("walk-forward 至少需要 10 个 tick".into()));
                }
                let cut = ((ticks.len() as f64 * split).round() as usize).clamp(1, ticks.len() - 1);
                let (in_sample, out_sample) = ticks.split_at(cut);
                tracing::info!(
                    cut,
                    total = ticks.len(),
                    split,
                    mode = m,
                    "启用 walk-forward（tick）：样本内 {} 个 / 样本外 {} 个",
                    in_sample.len(),
                    out_sample.len()
                );
                let run = |params: &std::collections::HashMap<String, f64>| {
                    let is_res = svc
                        .run_slice_ticks(&base, params, in_sample)
                        .map_err(|e| yixin_engine::EngineError::Internal(e.to_string()))?;
                    let oos_res = svc
                        .run_slice_ticks(&base, params, out_sample)
                        .map_err(|e| yixin_engine::EngineError::Internal(e.to_string()))?;
                    Ok(OptResult {
                        params: params.clone(),
                        metrics: is_res.metrics,
                        oos_metrics: Some(oos_res.metrics),
                        folds: Vec::new(),
                    })
                };
                match m {
                    "random" => run_random_opt(&req.grid, samples, seed, run),
                    "ga" => run_genetic_opt(&req.grid, ga_config, run),
                    _ => run_grid_opt(&req.grid, run),
                }
            }
            (OptData::Bars(bars), None, m) => {
                // 复用已加载的切片，避免逐组合重新读盘。
                let run = |params: &std::collections::HashMap<String, f64>| {
                    svc.run_slice(&base, params, &bars)
                        .map(|r| r.metrics)
                        .map_err(|e| yixin_engine::EngineError::Internal(e.to_string()))
                };
                if m == "random" {
                    run_random(&req.grid, samples, seed, run)
                } else if m == "ga" {
                    run_genetic(&req.grid, ga_config, run)
                } else {
                    run_grid(&req.grid, run)
                }
            }
            (OptData::Ticks(ticks), None, m) => {
                let run = |params: &std::collections::HashMap<String, f64>| {
                    svc.run_slice_ticks(&base, params, &ticks)
                        .map(|r| r.metrics)
                        .map_err(|e| yixin_engine::EngineError::Internal(e.to_string()))
                };
                if m == "random" {
                    run_random(&req.grid, samples, seed, run)
                } else if m == "ga" {
                    run_genetic(&req.grid, ga_config, run)
                } else {
                    run_grid(&req.grid, run)
                }
            }
        };
        // 敏感性分析两种模式都输出：random 的采样点同样能按轴聚合。
        let sens: Vec<AxisSensitivity> = sensitivity(&results, &req.grid);
        Ok(OptimizeResponse {
            combos,
            results,
            elapsed_ms: started.elapsed().as_millis() as u64,
            sensitivity: (!sens.is_empty()).then_some(sens),
        })
    }
}

/// 方便外部直接拿指标做对比。
pub fn metrics_of(result: &BacktestResult) -> &Metrics {
    &result.metrics
}
