//! 回放模式：把历史 K 线 / tick 按可配置流速重放给实盘策略引擎。
//!
//! 回放与回测共用同一份数据加载与排序口径：同数据、同参数下，模拟盘回放
//! 产生的行情事件序列与回测一致，从而保证「回测能跑通 = 回放能复现」。
//!
//! 本模块只负责「取数 + 流速」这一段；事件驱动的循环仍由调用方
//! （Tauri 后台线程 / CLI）按 [`ReplayPlan`] / [`TickReplayPlan`] 逐根喂给
//! `TradingService`。

use yixin_core::{Bar, Tick};

use super::backtest::BacktestService;
use yixin_scope_app::dto::SessionRequest;
use yixin_scope_app::error::{AppError, AppResult};

/// 回放节奏上限：再慢的流速也没有实际意义，避免线程长时间空转。
const MAX_INTERVAL_MS: u64 = 10_000;

/// 一次回放的数据与节奏。
#[derive(Debug, Clone)]
pub struct ReplayPlan {
    /// 已按 (时间, 合约) 归并排序的行情。
    pub bars: Vec<Bar>,
    /// 每根 bar 之间的间隔（毫秒），夹取到 `[1, 10000]`。
    pub interval_ms: u64,
}

/// 一次 tick 回放的数据与节奏。
#[derive(Debug, Clone)]
pub struct TickReplayPlan {
    /// 已按 (时间, 合约) 归并排序的 tick。
    pub ticks: Vec<Tick>,
    /// 每个 tick 之间的间隔（毫秒），夹取到 `[1, 10000]`。
    pub interval_ms: u64,
}

pub struct ReplayService {
    backtest: BacktestService,
}

impl ReplayService {
    pub fn new(backtest: BacktestService) -> Self {
        ReplayService { backtest }
    }

    /// 加载回放数据并确定流速。
    ///
    /// 主合约必须通过数据门禁（缺数据集直接报错）；其余订阅合约缺数据时
    /// 跳过（与 [`BacktestService::load_session_bars`] 同口径）。
    pub fn plan(&self, req: &SessionRequest, interval_ms: Option<u64>) -> AppResult<ReplayPlan> {
        self.backtest.preflight_session(req)?;
        let mut bars = self.backtest.load_session_bars(req)?;
        // 加载路径已排序，这里再兜底一次，确保回放顺序确定。
        bars.sort_by(|a, b| {
            a.dt.cmp(&b.dt)
                .then_with(|| a.instrument.cmp(&b.instrument))
        });
        let interval_ms = interval_ms.unwrap_or(60).clamp(1, MAX_INTERVAL_MS);
        Ok(ReplayPlan { bars, interval_ms })
    }

    /// 加载 tick 回放数据并确定流速。
    ///
    /// tick 回放不走 bar 数据门禁（tick 与 bar 是独立数据集），主合约在
    /// tick 库中没有数据时直接报错；`req.instruments` 中的其它合约有数据
    /// 一并回放，缺数据自动跳过。
    pub fn plan_ticks(
        &self,
        req: &SessionRequest,
        interval_ms: Option<u64>,
    ) -> AppResult<TickReplayPlan> {
        let data = self.backtest.data();
        let mut ticks = data.query_ticks(&req.instrument, req.from, req.to, None)?;
        if ticks.is_empty() {
            return Err(AppError::Invalid(format!(
                "合约 {} 在 tick 库中没有可用数据，无法回放",
                req.instrument
            )));
        }
        // 其余订阅合约：有数据一并回放，无数据跳过（与 bar 回放口径一致）。
        for inst in &req.instruments {
            if inst == &req.instrument {
                continue;
            }
            if let Ok(more) = data.query_ticks(inst, req.from, req.to, None) {
                ticks.extend(more);
            }
        }
        ticks.sort_by(|a, b| {
            a.dt.cmp(&b.dt)
                .then_with(|| a.instrument.cmp(&b.instrument))
        });
        ticks.dedup_by(|a, b| a.dt == b.dt && a.instrument == b.instrument);
        let interval_ms = interval_ms.unwrap_or(100).clamp(1, MAX_INTERVAL_MS);
        Ok(TickReplayPlan { ticks, interval_ms })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;
    use std::sync::Arc;
    use yixin_core::{InstrumentId, Price};
    use yixin_data::InstrumentSpecs;

    use yixin_scope_app::config::AppConfig;
    use yixin_scope_app::paths::AppPaths;
    use yixin_scope_app::services::DataService;

    fn minute_bar(id: &InstrumentId, minute: u32) -> Bar {
        let d = NaiveDate::from_ymd_opt(2026, 11, 24).unwrap();
        Bar::new(
            id.clone(),
            d,
            d.and_hms_opt(9, minute, 0).unwrap(),
            Price(3000),
            Price(3005),
            Price(2995),
            Price(3000),
            100,
            1000,
        )
    }

    #[test]
    fn plan_loads_sorted_bars_and_clamps_interval() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = AppPaths::new(tmp.path());
        let specs = Arc::new(InstrumentSpecs::new());
        let data = DataService::new(paths.clone(), &AppConfig::default(), specs.clone());
        let rb: InstrumentId = "SHFE.rb".parse().unwrap();
        let bars: Vec<Bar> = (1..=5).map(|m| minute_bar(&rb, m)).collect();
        data.store().append(&rb, "1m", &bars).unwrap();

        let svc = ReplayService::new(BacktestService::new(paths, specs, AppConfig::default()));
        let req = SessionRequest {
            instrument: "rb".into(),
            instruments: vec![],
            period: "1m".into(),
            from: None,
            to: None,
            initial_balance: None,
            slippage_ticks: None,
        };
        let plan = svc.plan(&req, Some(0)).unwrap();
        assert_eq!(plan.bars.len(), 5);
        assert_eq!(plan.interval_ms, 1, "间隔下限夹取到 1ms");
        assert!(plan.bars.windows(2).all(|w| w[0].dt <= w[1].dt));

        let fast = svc.plan(&req, Some(999_999)).unwrap().interval_ms;
        assert_eq!(fast, MAX_INTERVAL_MS, "间隔上限夹取");
        assert_eq!(svc.plan(&req, None).unwrap().interval_ms, 60);
    }

    #[test]
    fn plan_rejects_missing_primary_dataset() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = AppPaths::new(tmp.path());
        let specs = Arc::new(InstrumentSpecs::new());
        let svc = ReplayService::new(BacktestService::new(paths, specs, AppConfig::default()));
        let req = SessionRequest {
            instrument: "rb".into(),
            instruments: vec![],
            period: "1m".into(),
            from: None,
            to: None,
            initial_balance: None,
            slippage_ticks: None,
        };
        assert!(svc.plan(&req, None).is_err(), "缺数据集应阻断回放");
    }

    fn tick(inst: &InstrumentId, day: NaiveDate, sec: u32, px: i64) -> Tick {
        Tick {
            instrument: inst.clone(),
            trading_day: day,
            dt: day.and_hms_opt(9, 0, sec).unwrap(),
            last: Price(px),
            open: Price(px),
            high: Price(px),
            low: Price(px),
            pre_close: Price(px),
            volume: 10,
            open_interest: 1000,
            bid1: None,
            ask1: None,
            limit_up: None,
            limit_down: None,
            bids: Vec::new(),
            asks: Vec::new(),
        }
    }

    fn tick_session(instrument: &str, extra: Vec<&str>) -> SessionRequest {
        SessionRequest {
            instrument: instrument.into(),
            instruments: extra.into_iter().map(String::from).collect(),
            period: "tick".into(),
            from: None,
            to: None,
            initial_balance: None,
            slippage_ticks: None,
        }
    }

    #[test]
    fn plan_ticks_loads_sorted_and_clamps_interval() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = AppPaths::new(tmp.path());
        let specs = Arc::new(InstrumentSpecs::new());
        let data = DataService::new(paths.clone(), &AppConfig::default(), specs.clone());
        let rb: InstrumentId = "SHFE.rb".parse().unwrap();
        let day = NaiveDate::from_ymd_opt(2026, 11, 24).unwrap();
        let mut rec = yixin_data::TickRecorder::new(data.tick_root());
        // 乱序 push：查询路径应按时间排序。
        rec.push(tick(&rb, day, 2, 3002));
        rec.push(tick(&rb, day, 0, 3000));
        rec.push(tick(&rb, day, 1, 3001));
        rec.flush().unwrap();

        let svc = ReplayService::new(BacktestService::new(paths, specs, AppConfig::default()));
        let plan = svc
            .plan_ticks(&tick_session("rb", vec![]), Some(0))
            .unwrap();
        assert_eq!(plan.ticks.len(), 3);
        assert!(plan.ticks.windows(2).all(|w| w[0].dt <= w[1].dt));
        assert_eq!(plan.interval_ms, 1, "间隔下限夹取到 1ms");

        let fast = svc
            .plan_ticks(&tick_session("rb", vec![]), Some(999_999))
            .unwrap()
            .interval_ms;
        assert_eq!(fast, MAX_INTERVAL_MS, "间隔上限夹取");
        assert_eq!(
            svc.plan_ticks(&tick_session("rb", vec![]), None)
                .unwrap()
                .interval_ms,
            100,
            "tick 默认流速 100ms"
        );
    }

    #[test]
    fn plan_ticks_skips_missing_secondary_instruments() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = AppPaths::new(tmp.path());
        let specs = Arc::new(InstrumentSpecs::new());
        let data = DataService::new(paths.clone(), &AppConfig::default(), specs.clone());
        let rb: InstrumentId = "SHFE.rb".parse().unwrap();
        let day = NaiveDate::from_ymd_opt(2026, 11, 24).unwrap();
        let mut rec = yixin_data::TickRecorder::new(data.tick_root());
        rec.push(tick(&rb, day, 0, 3000));
        rec.flush().unwrap();

        let svc = ReplayService::new(BacktestService::new(paths, specs, AppConfig::default()));
        // 次要合约 hc 没有 tick 数据：自动跳过，不阻断回放。
        let plan = svc
            .plan_ticks(&tick_session("rb", vec!["hc"]), None)
            .unwrap();
        assert_eq!(plan.ticks.len(), 1);
    }

    #[test]
    fn plan_ticks_rejects_empty_primary() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = AppPaths::new(tmp.path());
        let specs = Arc::new(InstrumentSpecs::new());
        let svc = ReplayService::new(BacktestService::new(paths, specs, AppConfig::default()));
        assert!(
            svc.plan_ticks(&tick_session("rb", vec![]), None).is_err(),
            "主合约无 tick 数据应阻断回放"
        );
    }
}
