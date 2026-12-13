//! 数据中枢：持有路径、规格、日历与数据修订号。

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use yixin_core::TradingCalendar;
use yixin_data::{BarStore, InstrumentSpecs, TickRecorder};

use crate::config::{AppConfig, load_calendar};
use crate::dto::ClearReport;
use crate::error::AppResult;
use crate::paths::AppPaths;

use super::DataService;

/// 全局数据中枢：桌面端只建一个，持有路径、规格、日历与数据修订号。
///
/// 具体读写仍由 [`DataService`] 完成；这里负责避免每次请求重复读配置，
/// 并为数据变更广播提供进程内修订号。
pub struct DataHub {
    paths: AppPaths,
    data_root: RwLock<PathBuf>,
    specs: RwLock<Arc<InstrumentSpecs>>,
    calendar: RwLock<TradingCalendar>,
    revision: AtomicU64,
    /// 实时 tick 攒批落盘；根目录随数据目录切换而重建。
    tick_recorder: Mutex<TickRecorder>,
}

impl DataHub {
    pub fn new(paths: AppPaths, config: &AppConfig, specs: Arc<InstrumentSpecs>) -> Self {
        let calendar = load_calendar(paths.calendar_file()).unwrap_or_default();
        Self::with_calendar(paths, config, specs, calendar)
    }

    /// 用已加载的日历构造。
    pub fn with_calendar(
        paths: AppPaths,
        config: &AppConfig,
        specs: Arc<InstrumentSpecs>,
        calendar: TradingCalendar,
    ) -> Self {
        let data_root = config.data_root(&paths);
        DataHub {
            data_root: RwLock::new(data_root.clone()),
            paths,
            specs: RwLock::new(specs),
            calendar: RwLock::new(calendar),
            revision: AtomicU64::new(0),
            tick_recorder: Mutex::new(TickRecorder::new(data_root.join("ticks"))),
        }
    }

    pub fn paths(&self) -> &AppPaths {
        &self.paths
    }

    pub fn data_root(&self) -> PathBuf {
        self.data_root
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn specs(&self) -> Arc<InstrumentSpecs> {
        self.specs.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn calendar(&self) -> TradingCalendar {
        self.calendar
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// 配置保存后同步数据根目录，避免改配置必须重启。
    ///
    /// 数据根目录变化时，旧目录的读缓存与新目录的 tick 落盘目标一起切换。
    pub fn apply_config(&self, config: &AppConfig) {
        let previous = self.data_root();
        let current = config.data_root(&self.paths);
        *self.data_root.write().unwrap_or_else(|e| e.into_inner()) = current.clone();
        if previous != current {
            BarStore::new(previous).clear_read_cache();
            *self.tick_recorder.lock().unwrap_or_else(|e| e.into_inner()) =
                TickRecorder::new(current.join("ticks"));
        }
    }

    /// 合约规格热替换（CTP 合约表刷新 / 界面保存品种规格）。
    pub fn replace_specs(&self, specs: Arc<InstrumentSpecs>) {
        *self.specs.write().unwrap_or_else(|e| e.into_inner()) = specs;
    }

    /// 数据修订号：每次导入 / 删除 / 更新成功后自增，前端据此刷新各页。
    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::SeqCst)
    }

    pub fn bump_revision(&self) -> u64 {
        self.revision.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub fn data(&self) -> DataService {
        DataService::with_parts(
            self.paths.clone(),
            self.data_root(),
            self.specs(),
            self.calendar(),
        )
    }

    pub fn store(&self) -> BarStore {
        BarStore::new(self.data_root())
    }

    /// 清空行情数据库：清空 K 线与 tick 落盘文件，并丢弃实时 tick 缓冲。
    ///
    /// 缓冲必须先丢弃，否则正在采集的旧 tick 会在清空后又被写回磁盘。
    pub fn clear_data(&self, scope: &str, dry_run: bool) -> AppResult<ClearReport> {
        let report = self.data().clear_data(scope, dry_run)?;
        let scope = scope.trim().to_ascii_lowercase();
        let touches_ticks = scope.is_empty() || matches!(scope.as_str(), "all" | "ticks");
        if !dry_run && touches_ticks {
            self.tick_recorder
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clear_buffered();
        }
        Ok(report)
    }

    /// 实时 tick 攒批：行情回调线程只 push，落盘交给 [`Self::flush_ticks`] 节流。
    pub fn record_tick(&self, tick: yixin_core::Tick) {
        self.tick_recorder
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(tick);
    }

    /// 到期（500ms）才落盘；未到期时是空操作。
    pub fn flush_ticks(&self) {
        let mut guard = self.tick_recorder.lock().unwrap_or_else(|e| e.into_inner());
        if let Err(e) = guard.flush_if_due() {
            tracing::warn!(error = %e, "tick 落盘失败");
        }
    }

    /// 收市 / 停止订阅：写完缓冲区，并把本次会话涉及的交易日合并成单文件。
    pub fn finish_ticks(&self, days: &[chrono::NaiveDate]) {
        let mut guard = self.tick_recorder.lock().unwrap_or_else(|e| e.into_inner());
        if let Err(e) = guard.flush() {
            tracing::warn!(error = %e, "tick 收尾落盘失败");
        }
        let mut merged = 0;
        for day in days {
            match guard.compact(*day) {
                Ok(n) => merged += n,
                Err(e) => tracing::warn!(error = %e, day = %day, "tick 合并失败"),
            }
        }
        if merged > 0 {
            tracing::info!(ticks = merged, "tick 小文件已合并");
        }
    }
}
