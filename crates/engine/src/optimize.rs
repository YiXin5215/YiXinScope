//! 参数扫描（网格搜索 / 随机搜索）与参数敏感性分析。
//!
//! 只做一件事：把「参数组合 → 回测」的脏活并行化，并按统一口径排序。
//! 组合之间完全独立，禁止共享可变状态，否则并行结果不可复现。

use std::collections::HashMap;

use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::errors::Result;
use crate::metrics::Metrics;

/// 参数网格：每个轴是一个「参数名 → 候选值」。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ts_rs::TS)]
pub struct ParamGrid {
    axes: Vec<(String, Vec<f64>)>,
}

impl ParamGrid {
    pub fn new() -> Self {
        ParamGrid::default()
    }

    /// 追加一个参数轴（链式）。
    pub fn axis(mut self, name: impl Into<String>, values: Vec<f64>) -> Self {
        self.push_axis(name, values);
        self
    }

    pub fn push_axis(&mut self, name: impl Into<String>, values: Vec<f64>) {
        self.axes.push((name.into(), values));
    }

    pub fn axes(&self) -> &[(String, Vec<f64>)] {
        &self.axes
    }

    /// 是否未配置任何参数轴。
    pub fn is_empty(&self) -> bool {
        self.axes.is_empty()
    }

    /// 组合总数；无参数轴时视为「用默认参数跑一次」。
    pub fn len(&self) -> usize {
        if self.axes.is_empty() {
            return 1;
        }
        self.axes.iter().map(|(_, v)| v.len()).product()
    }

    /// 笛卡尔积展开；任一轴没有候选值时返回空。
    pub fn combos(&self) -> Vec<HashMap<String, f64>> {
        let mut out: Vec<HashMap<String, f64>> = vec![HashMap::new()];
        for (name, values) in &self.axes {
            if values.is_empty() {
                return Vec::new();
            }
            let mut next = Vec::with_capacity(out.len() * values.len());
            for base in &out {
                for v in values {
                    let mut params = base.clone();
                    params.insert(name.clone(), *v);
                    next.push(params);
                }
            }
            out = next;
        }
        out
    }
}

/// 单个参数组合的结果。
#[derive(Debug, Clone, Serialize, Deserialize, ts_rs::TS)]
pub struct OptResult {
    #[ts(type = "Record<string, number>")]
    pub params: HashMap<String, f64>,
    /// 样本内（或全样本）指标。
    pub metrics: Metrics,
    /// 样本外指标：仅 walk-forward 模式存在。
    #[serde(default)]
    pub oos_metrics: Option<Metrics>,
}

impl OptResult {
    /// 排序评分：优先卡玛，其次夏普，最后年化收益。
    ///
    /// 用卡玛而不是单纯收益，避免选出「高收益 + 巨回撤」的组合。
    /// walk-forward 模式下用样本外指标评分，降低过拟合。
    pub fn score(&self) -> f64 {
        let m = self.oos_metrics.as_ref().unwrap_or(&self.metrics);
        if let Some(c) = m.calmar {
            c
        } else if let Some(s) = m.sharpe {
            s
        } else {
            m.annualized_return_pct
        }
    }
}

/// 并行跑完整个网格，返回按评分降序排列的结果（失败组合跳过并告警）。
///
/// `run` 必须是无副作用的纯函数式闭包：每个组合都会新建一份策略/账户。
pub fn run_grid<F>(grid: &ParamGrid, run: F) -> Vec<OptResult>
where
    F: Fn(&HashMap<String, f64>) -> Result<Metrics> + Sync + Send,
{
    run_grid_opt(grid, |params| {
        let metrics = run(params)?;
        Ok(OptResult {
            params: params.clone(),
            metrics,
            oos_metrics: None,
        })
    })
}

/// 与 [`run_grid`] 相同，但允许每个组合返回完整 `OptResult`（含样本外指标）。
pub fn run_grid_opt<F>(grid: &ParamGrid, run: F) -> Vec<OptResult>
where
    F: Fn(&HashMap<String, f64>) -> Result<OptResult> + Sync + Send,
{
    let combos = grid.combos();
    let mut out: Vec<OptResult> = combos
        .par_iter()
        .filter_map(|params| match run(params) {
            Ok(result) => Some(result),
            Err(e) => {
                tracing::warn!(params = ?params, error = %e, "参数组合失败，已跳过");
                None
            }
        })
        .collect();
    out.sort_by(|a, b| {
        b.score()
            .partial_cmp(&a.score())
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    out
}

/// 确定性随机数（xorshift64*）。
///
/// 同一种子在任何平台/线程数下产生同一序列——随机搜索必须可复现，
/// 否则「换个 seed 结果变好」和「参数真的变好」无法区分。
struct XorShift(u64);

impl XorShift {
    /// 生成 [0, 1) 的均匀浮点。
    fn next_f64(&mut self) -> f64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        let v = x.wrapping_mul(0x2545_F491_4F6C_DD1D);
        (v >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// 在每个参数轴的 `[min, max]` 区间内均匀采样 `samples` 个组合（确定性）。
///
/// 网格声明仍是「参数名 → 候选值」，随机搜索只取候选值的 min/max 作为采样
/// 区间，不做笛卡尔积——组合爆炸时用少量随机样本覆盖同一空间。
/// 无参数轴时与网格口径一致：用默认参数跑一次；任一轴候选值为空则无组合。
fn sample_combos(grid: &ParamGrid, samples: usize, seed: u64) -> Vec<HashMap<String, f64>> {
    if grid.axes().iter().any(|(_, v)| v.is_empty()) {
        return Vec::new();
    }
    if grid.is_empty() {
        return vec![HashMap::new()];
    }
    let mut rng = XorShift(seed.max(1));
    let mut out = Vec::with_capacity(samples);
    for _ in 0..samples {
        let mut params = HashMap::new();
        for (name, values) in grid.axes() {
            let lo = values.iter().cloned().fold(f64::INFINITY, f64::min);
            let hi = values.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
            if hi > lo {
                params.insert(name.clone(), lo + rng.next_f64() * (hi - lo));
            } else {
                // 单值轴固定取值，不消耗随机数。
                params.insert(name.clone(), lo);
            }
        }
        out.push(params);
    }
    out
}

/// 随机搜索：每个轴在候选值范围内均匀采样 `samples` 次。
///
/// 适用场景：网格全扫组合数爆炸（如 6 轴 × 10 值 = 10^6），用几百个随机
/// 样本近似覆盖。结果按评分降序排列，与网格搜索同一排序口径。
pub fn run_random<F>(grid: &ParamGrid, samples: usize, seed: u64, run: F) -> Vec<OptResult>
where
    F: Fn(&HashMap<String, f64>) -> Result<Metrics> + Sync + Send,
{
    run_random_opt(grid, samples, seed, |params| {
        let metrics = run(params)?;
        Ok(OptResult {
            params: params.clone(),
            metrics,
            oos_metrics: None,
        })
    })
}

/// 与 [`run_random`] 相同，但允许每个采样返回完整 `OptResult`（含样本外指标）。
pub fn run_random_opt<F>(grid: &ParamGrid, samples: usize, seed: u64, run: F) -> Vec<OptResult>
where
    F: Fn(&HashMap<String, f64>) -> Result<OptResult> + Sync + Send,
{
    let combos = sample_combos(grid, samples, seed);
    let mut out: Vec<OptResult> = combos
        .par_iter()
        .filter_map(|params| match run(params) {
            Ok(result) => Some(result),
            Err(e) => {
                tracing::warn!(params = ?params, error = %e, "随机采样组合失败，已跳过");
                None
            }
        })
        .collect();
    out.sort_by(|a, b| {
        b.score()
            .partial_cmp(&a.score())
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    out
}

/// 遗传算法配置。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, ts_rs::TS)]
pub struct GaConfig {
    /// 种群规模（至少 2）。
    pub population_size: usize,
    /// 迭代代数。
    pub generations: usize,
    /// 交叉概率（0~1）。
    pub crossover_rate: f64,
    /// 每轴变异概率（0~1）。
    pub mutation_rate: f64,
    /// 每代保留的最优个体数。
    pub elitism: usize,
    /// 随机种子（同一种子产生同一进化轨迹）。
    pub seed: u64,
}

impl Default for GaConfig {
    fn default() -> Self {
        GaConfig {
            population_size: 32,
            generations: 10,
            crossover_rate: 0.8,
            mutation_rate: 0.1,
            elitism: 2,
            seed: 42,
        }
    }
}

/// 参数轴的采样区间（min/max）。
fn axis_ranges(grid: &ParamGrid) -> Option<Vec<(String, f64, f64)>> {
    let mut out = Vec::with_capacity(grid.axes().len());
    for (name, values) in grid.axes() {
        if values.is_empty() {
            return None;
        }
        let lo = values.iter().copied().fold(f64::INFINITY, f64::min);
        let hi = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        out.push((name.clone(), lo, hi));
    }
    Some(out)
}

fn random_params(ranges: &[(String, f64, f64)], rng: &mut XorShift) -> HashMap<String, f64> {
    ranges
        .iter()
        .map(|(name, lo, hi)| {
            let v = if *hi > *lo {
                *lo + rng.next_f64() * (hi - lo)
            } else {
                *lo
            };
            (name.clone(), v)
        })
        .collect()
}

/// 参数组合指纹（按参数名排序，用于存档去重）。
fn params_key(params: &HashMap<String, f64>) -> String {
    let mut items: Vec<(&String, &f64)> = params.iter().collect();
    items.sort_by(|a, b| a.0.cmp(b.0));
    let mut key = String::with_capacity(items.len() * 16);
    for (k, v) in items {
        let _ = std::fmt::Write::write_fmt(&mut key, format_args!("{k}={:?};", v.to_bits()));
    }
    key
}

/// 遗传算法优化：与网格/随机搜索同一评分口径（[`OptResult::score`]）。
///
/// 实现要点：
/// - 初始种群在每轴 `[min, max]` 内均匀采样；
/// - 锦标赛选择 + 均匀交叉 + 逐轴高斯扰动变异；
/// - 每代保留 `elitism` 个最优个体；
/// - 全部评估过的不同参数组合去重后按评分降序返回，便于与网格结果对比。
pub fn run_genetic<F>(grid: &ParamGrid, config: GaConfig, run: F) -> Vec<OptResult>
where
    F: Fn(&HashMap<String, f64>) -> Result<Metrics> + Sync + Send,
{
    run_genetic_opt(grid, config, |params| {
        let metrics = run(params)?;
        Ok(OptResult {
            params: params.clone(),
            metrics,
            oos_metrics: None,
        })
    })
}

/// 与 [`run_genetic`] 相同，但允许每个个体返回完整 `OptResult`（含样本外指标）。
pub fn run_genetic_opt<F>(grid: &ParamGrid, config: GaConfig, run: F) -> Vec<OptResult>
where
    F: Fn(&HashMap<String, f64>) -> Result<OptResult> + Sync + Send,
{
    let Some(ranges) = axis_ranges(grid) else {
        return Vec::new();
    };
    if ranges.is_empty() {
        // 无参数轴：与网格口径一致，跑一次默认参数。
        return match run(&HashMap::new()) {
            Ok(mut r) => {
                r.params = HashMap::new();
                vec![r]
            }
            Err(e) => {
                tracing::warn!(error = %e, "默认参数组合失败");
                Vec::new()
            }
        };
    }
    let pop_size = config.population_size.max(2);
    let generations = config.generations.max(1);
    let elitism = config.elitism.min(pop_size.saturating_sub(1));
    let crossover_rate = config.crossover_rate.clamp(0.0, 1.0);
    let mutation_rate = config.mutation_rate.clamp(0.0, 1.0);
    let mut rng = XorShift(config.seed.max(1));

    let mut population: Vec<HashMap<String, f64>> = (0..pop_size)
        .map(|_| random_params(&ranges, &mut rng))
        .collect();
    let mut archive: HashMap<String, OptResult> = HashMap::new();

    for _gen in 0..generations {
        let evaluated: Vec<OptResult> = population
            .par_iter()
            .filter_map(|params| match run(params) {
                Ok(result) => Some(result),
                Err(e) => {
                    tracing::warn!(params = ?params, error = %e, "GA 个体评估失败，已跳过");
                    None
                }
            })
            .collect();
        if evaluated.is_empty() {
            break;
        }
        for r in &evaluated {
            archive
                .entry(params_key(&r.params))
                .or_insert_with(|| r.clone());
        }
        // 按评分降序：前 elitism 个直接进入下一代。
        let mut ranked: Vec<OptResult> = evaluated;
        ranked.sort_by(|a, b| {
            b.score()
                .partial_cmp(&a.score())
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let elites: Vec<HashMap<String, f64>> = ranked
            .iter()
            .take(elitism)
            .map(|r| r.params.clone())
            .collect();

        // 锦标赛选择：从当前种群随机取两个，返回评分更高者。
        let select = |rng: &mut XorShift, pool: &[OptResult]| -> HashMap<String, f64> {
            let a = (rng.next_f64() * pool.len() as f64).floor() as usize % pool.len();
            let b = (rng.next_f64() * pool.len() as f64).floor() as usize % pool.len();
            pool[if pool[a].score() >= pool[b].score() {
                a
            } else {
                b
            }]
            .params
            .clone()
        };

        let mut next: Vec<HashMap<String, f64>> = elites;
        while next.len() < pop_size {
            let mut child = select(&mut rng, &ranked);
            if rng.next_f64() < crossover_rate {
                let other = select(&mut rng, &ranked);
                for (name, _lo, _hi) in &ranges {
                    if rng.next_f64() < 0.5 {
                        if let Some(v) = other.get(name) {
                            child.insert(name.clone(), *v);
                        }
                    }
                }
            }
            for (name, lo, hi) in &ranges {
                if rng.next_f64() < mutation_rate && *hi > *lo {
                    let jitter = (rng.next_f64() - 0.5) * (hi - lo) * 0.2;
                    let base = child.get(name).copied().unwrap_or(*lo);
                    child.insert(name.clone(), (base + jitter).clamp(*lo, *hi));
                }
            }
            next.push(child);
        }
        population = next;
    }

    let mut out: Vec<OptResult> = archive.into_values().collect();
    out.sort_by(|a, b| {
        b.score()
            .partial_cmp(&a.score())
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    out
}

/// 单个参数轴敏感性曲线上的一个取值点。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, ts_rs::TS)]
pub struct SensitivityPoint {
    /// 参数取值。
    pub value: f64,
    /// 该取值下的最高评分（其余参数取到各自最优时的上界）。
    pub best: f64,
    /// 该取值下的平均评分。
    pub mean: f64,
    /// 评分标准差：越大说明其余参数对结果的影响越强，该轴越敏感。
    pub std: f64,
    /// 参与聚合的样本数。
    pub count: usize,
}

/// 单个参数轴的敏感性聚合。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ts_rs::TS)]
pub struct AxisSensitivity {
    pub param: String,
    pub points: Vec<SensitivityPoint>,
}

/// 参数敏感性分析：按参数轴把结果按取值分组，聚合评分（best/mean/std）。
///
/// 用途：判断优化结果的稳健性——
/// - `best` 平坦且 `std` 小：结果对该参数不敏感（稳健）；
/// - `best` 单峰陡峭且 `std` 大：最优值是过拟合出来的（换邻值就崩）。
/// 评分口径与 [`OptResult::score`] 一致；非有限评分（NaN/Inf）不参与聚合。
pub fn sensitivity(results: &[OptResult], grid: &ParamGrid) -> Vec<AxisSensitivity> {
    let mut out = Vec::new();
    for (name, _) in grid.axes() {
        // BTreeMap 按取值升序输出，保证曲线点顺序稳定。
        let mut by_value: std::collections::BTreeMap<u64, (f64, Vec<f64>)> =
            std::collections::BTreeMap::new();
        for r in results {
            let Some(v) = r.params.get(name) else {
                continue;
            };
            let s = r.score();
            if !s.is_finite() {
                continue;
            }
            // f64 直接作 key 有 NaN 陷阱，改用位模式作 key（顺序随后显式重排）。
            let key = v.to_bits();
            by_value
                .entry(key)
                .or_insert_with(|| (*v, Vec::new()))
                .1
                .push(s);
        }
        if by_value.is_empty() {
            continue;
        }
        let mut points: Vec<SensitivityPoint> = by_value
            .into_values()
            .map(|(value, scores)| {
                let best = scores.iter().copied().fold(f64::MIN, f64::max);
                let mean = scores.iter().sum::<f64>() / scores.len() as f64;
                let var =
                    scores.iter().map(|s| (s - mean).powi(2)).sum::<f64>() / scores.len() as f64;
                SensitivityPoint {
                    value,
                    best,
                    mean,
                    std: var.sqrt(),
                    count: scores.len(),
                }
            })
            .collect();
        // to_bits 键序不等于数值序（负数符号位），按取值重排保证曲线点升序。
        points.sort_by(|a, b| {
            a.value
                .partial_cmp(&b.value)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        out.push(AxisSensitivity {
            param: name.clone(),
            points,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::errors::EngineError;

    fn metrics_with(calmar: Option<f64>, sharpe: Option<f64>, annual: f64) -> Metrics {
        Metrics {
            calmar,
            sharpe,
            annualized_return_pct: annual,
            ..Metrics::default()
        }
    }

    #[test]
    fn combo_count_is_cartesian_product() {
        let grid = ParamGrid::new()
            .axis("fast", vec![5.0, 10.0])
            .axis("slow", vec![20.0, 30.0, 60.0]);
        assert_eq!(grid.len(), 6);
        let combos = grid.combos();
        assert_eq!(combos.len(), 6);
        assert!(combos.iter().all(|p| p.len() == 2));
        assert!(
            combos
                .iter()
                .any(|p| p["fast"] == 10.0 && p["slow"] == 60.0)
        );
    }

    #[test]
    fn empty_grid_runs_once_with_default_params() {
        let grid = ParamGrid::new();
        assert_eq!(grid.len(), 1);
        assert_eq!(grid.combos().len(), 1);
        let results = run_grid(&grid, |_| Ok(metrics_with(Some(1.0), None, 0.0)));
        assert_eq!(results.len(), 1);
        assert!(results[0].params.is_empty());
    }

    #[test]
    fn empty_axis_produces_no_combo() {
        let grid = ParamGrid::new().axis("fast", vec![]);
        assert_eq!(grid.len(), 0);
        assert!(grid.combos().is_empty());
        assert!(run_grid(&grid, |_| Ok(Metrics::default())).is_empty());
    }

    #[test]
    fn results_are_sorted_by_score() {
        let grid = ParamGrid::new()
            .axis("fast", vec![1.0, 2.0])
            .axis("slow", vec![3.0, 4.0]);
        let results = run_grid(&grid, |p| {
            Ok(metrics_with(Some(p["slow"] - p["fast"]), None, 0.0))
        });
        assert_eq!(results.len(), 4);
        assert!(results.windows(2).all(|w| w[0].score() >= w[1].score()));
        assert_eq!(results[0].params["fast"], 1.0);
        assert_eq!(results[0].params["slow"], 4.0);
    }

    #[test]
    fn failing_combo_is_skipped() {
        let grid = ParamGrid::new().axis("fast", vec![1.0, 2.0, 3.0]);
        let results = run_grid(&grid, |p| {
            if p["fast"] > 2.0 {
                Err(EngineError::Internal("模拟失败".into()))
            } else {
                Ok(Metrics::default())
            }
        });
        assert_eq!(results.len(), 2);
    }

    #[test]
    fn score_prefers_calmar_then_sharpe_then_return() {
        let a = OptResult {
            params: HashMap::new(),
            metrics: metrics_with(Some(2.0), Some(9.0), 100.0),
            oos_metrics: None,
        };
        let b = OptResult {
            params: HashMap::new(),
            metrics: metrics_with(None, Some(1.5), 50.0),
            oos_metrics: None,
        };
        let c = OptResult {
            params: HashMap::new(),
            metrics: metrics_with(None, None, 30.0),
            oos_metrics: None,
        };
        assert_eq!(a.score(), 2.0);
        assert_eq!(b.score(), 1.5);
        assert_eq!(c.score(), 30.0);
    }

    #[test]
    fn score_prefers_out_of_sample_when_present() {
        let r = OptResult {
            params: HashMap::new(),
            metrics: metrics_with(Some(9.0), None, 100.0),
            oos_metrics: Some(metrics_with(Some(1.2), None, 10.0)),
        };
        assert_eq!(r.score(), 1.2);
    }

    #[test]
    fn run_grid_opt_keeps_oos_metrics() {
        let grid = ParamGrid::new().axis("fast", vec![1.0, 2.0]);
        let results = run_grid_opt(&grid, |p| {
            Ok(OptResult {
                params: p.clone(),
                metrics: metrics_with(Some(1.0), None, 0.0),
                oos_metrics: Some(metrics_with(Some(p["fast"]), None, 0.0)),
            })
        });
        assert_eq!(results.len(), 2);
        assert!(results[0].oos_metrics.is_some());
        assert_eq!(results[0].params["fast"], 2.0);
    }

    /* ------------------------- 随机搜索 ------------------------- */

    #[test]
    fn random_search_is_deterministic_and_in_range() {
        let grid = ParamGrid::new()
            .axis("fast", vec![5.0, 20.0])
            .axis("slow", vec![30.0, 60.0]);
        let a = run_random(&grid, 32, 42, |p| {
            Ok(metrics_with(Some(p["fast"] + p["slow"]), None, 0.0))
        });
        let b = run_random(&grid, 32, 42, |p| {
            Ok(metrics_with(Some(p["fast"] + p["slow"]), None, 0.0))
        });
        assert_eq!(a.len(), 32);
        // 同一种子必须产出同一参数组合（OptResult 未派生 PartialEq，比较参数表）。
        let pa: Vec<_> = a.iter().map(|r| r.params.clone()).collect();
        let pb: Vec<_> = b.iter().map(|r| r.params.clone()).collect();
        assert_eq!(pa, pb, "同一种子必须产出同一参数组合与同一结果");
        let c = run_random(&grid, 32, 7, |p| {
            Ok(metrics_with(Some(p["fast"] + p["slow"]), None, 0.0))
        });
        let pc: Vec<_> = c.iter().map(|r| r.params.clone()).collect();
        assert!(pa.iter().zip(pc.iter()).any(|(x, y)| x != y));
        // 采样值必须落在各轴候选值区间内。
        for r in &a {
            assert!((5.0..=20.0).contains(&r.params["fast"]));
            assert!((30.0..=60.0).contains(&r.params["slow"]));
        }
    }

    #[test]
    fn random_search_handles_single_value_and_empty_axes() {
        // 单值轴：固定取值。
        let grid = ParamGrid::new()
            .axis("fast", vec![5.0])
            .axis("slow", vec![30.0, 60.0]);
        let r = run_random(&grid, 8, 1, |_| Ok(Metrics::default()));
        assert_eq!(r.len(), 8);
        assert!(r.iter().all(|x| x.params["fast"] == 5.0));
        // 候选值为空的轴：无组合。
        let bad = ParamGrid::new().axis("fast", vec![]);
        assert!(run_random(&bad, 8, 1, |_| Ok(Metrics::default())).is_empty());
        // 无参数轴：跑一次默认参数（与网格口径一致）。
        let none = ParamGrid::new();
        let r2 = run_random(&none, 8, 1, |_| Ok(Metrics::default()));
        assert_eq!(r2.len(), 1);
    }

    /* ------------------------- 敏感性分析 ------------------------- */

    #[test]
    fn sensitivity_aggregates_by_axis_value() {
        let grid = ParamGrid::new()
            .axis("fast", vec![1.0, 2.0])
            .axis("slow", vec![3.0, 4.0]);
        // fast=1 → 评 10；fast=2 → 评 2：fast 轴敏感，slow 轴不敏感。
        let results = run_grid(&grid, |p| {
            Ok(metrics_with(
                Some(if p["fast"] < 1.5 { 10.0 } else { 2.0 }),
                None,
                0.0,
            ))
        });
        let sens = sensitivity(&results, &grid);
        assert_eq!(sens.len(), 2);
        let fast = sens.iter().find(|s| s.param == "fast").unwrap();
        assert_eq!(fast.points.len(), 2);
        assert!(fast.points[0].value < fast.points[1].value, "按取值升序");
        assert_eq!(fast.points[0].best, 10.0);
        assert_eq!(fast.points[0].mean, 10.0);
        assert_eq!(fast.points[0].std, 0.0, "fast=1 时两个 slow 组合评分相同");
        assert_eq!(fast.points[1].best, 2.0);
        let slow = sens.iter().find(|s| s.param == "slow").unwrap();
        // slow 每个取值下都同时出现 fast=1/2 的结果 → std > 0。
        assert!(slow.points.iter().all(|p| p.std > 0.0));
    }

    #[test]
    fn sensitivity_skips_non_finite_scores_and_missing_params() {
        let grid = ParamGrid::new().axis("fast", vec![1.0, 2.0]);
        let results = vec![
            OptResult {
                params: HashMap::from([("fast".to_string(), 1.0)]),
                metrics: metrics_with(Some(f64::NAN), None, 0.0),
                oos_metrics: None,
            },
            OptResult {
                params: HashMap::new(), // 没有该参数 → 跳过
                metrics: metrics_with(Some(5.0), None, 0.0),
                oos_metrics: None,
            },
            OptResult {
                params: HashMap::from([("fast".to_string(), 2.0)]),
                metrics: metrics_with(Some(3.0), None, 0.0),
                oos_metrics: None,
            },
        ];
        let sens = sensitivity(&results, &grid);
        assert_eq!(sens.len(), 1);
        assert_eq!(sens[0].points.len(), 1, "NaN 评分与无参数样本均被剔除");
        assert_eq!(sens[0].points[0].value, 2.0);
        assert_eq!(sens[0].points[0].best, 3.0);
    }

    /* ------------------------- 遗传算法 ------------------------- */

    /// 单峰目标：x 越接近 3 分越高。
    fn peak_score(x: f64) -> Metrics {
        metrics_with(Some(-(x - 3.0).powi(2)), None, 0.0)
    }

    #[test]
    fn genetic_converges_to_single_peak_and_is_deterministic() {
        let grid = ParamGrid::new().axis("x", vec![0.0, 10.0]);
        let cfg = GaConfig {
            population_size: 20,
            generations: 15,
            seed: 7,
            ..GaConfig::default()
        };
        let a = run_genetic(&grid, cfg, |p| Ok(peak_score(p["x"])));
        let b = run_genetic(&grid, cfg, |p| Ok(peak_score(p["x"])));
        assert_eq!(
            a.iter().map(|r| r.params.clone()).collect::<Vec<_>>(),
            b.iter().map(|r| r.params.clone()).collect::<Vec<_>>(),
            "同一种子必须产生同一进化轨迹"
        );
        assert!(!a.is_empty());
        assert!(a.windows(2).all(|w| w[0].score() >= w[1].score()));
        // 最优点应落在峰值 3 附近（允许 0.5 的采样误差）。
        assert!(
            (a[0].params["x"] - 3.0).abs() < 0.5,
            "GA 应收敛到单峰最优附近，实际 {}",
            a[0].params["x"]
        );
        // 所有个体都在轴区间内。
        assert!(a.iter().all(|r| (0.0..=10.0).contains(&r.params["x"])));
    }

    #[test]
    fn genetic_handles_empty_axes() {
        // 无参数轴：跑一次默认参数。
        let none = run_genetic(&ParamGrid::new(), GaConfig::default(), |_| {
            Ok(metrics_with(Some(1.0), None, 0.0))
        });
        assert_eq!(none.len(), 1);
        assert!(none[0].params.is_empty());
        // 候选值为空的轴：无结果。
        let bad = ParamGrid::new().axis("x", vec![]);
        assert!(run_genetic(&bad, GaConfig::default(), |_| Ok(Metrics::default())).is_empty());
    }
}
