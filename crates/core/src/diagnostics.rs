//! 系统自检与运行指标：纯类型 + 原子计数器，无 IO、无第三方依赖。
//!
//! 自检结果由壳层（Tauri / CLI）按需采集后填充；这里只定义 wire 结构与
//! 计数器的线程安全实现，保证 core 不反向依赖上层。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// 自检项级别。声明顺序即严重度，便于取整体状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
pub enum HealthLevel {
    Ok,
    Warn,
    Error,
}

/// 单条自检结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct HealthCheck {
    /// 检查项名称（UI 直接展示）。
    pub name: String,
    pub level: HealthLevel,
    /// 可读说明；正常项也应给出关键数值。
    pub detail: String,
}

/// 系统健康快照。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SystemHealth {
    pub checks: Vec<HealthCheck>,
    /// 全部检查项中的最高严重度。
    pub overall: HealthLevel,
}

impl SystemHealth {
    /// 由检查项汇总整体状态（无检查项视为 Ok）。
    pub fn from_checks(checks: Vec<HealthCheck>) -> Self {
        let overall = checks
            .iter()
            .map(|c| c.level)
            .max()
            .unwrap_or(HealthLevel::Ok);
        SystemHealth { checks, overall }
    }
}

/// 运行指标快照（可序列化，供 Tauri 命令直接返回）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, TS)]
pub struct RuntimeMetrics {
    /// 引擎处理的事件总数（bar/tick/回报/定时器等）。
    pub events_processed: u64,
    /// 行情网关收到的 tick 数。
    pub md_ticks: u64,
    /// 事件从投递到处理的最大间隔（毫秒）：反映积压趋势，非单事件精确延迟。
    pub loop_lag_ms_max: u64,
    /// Parquet 写盘累计耗时（微秒）。
    pub parquet_write_us_total: u64,
    /// 单次 Parquet 写盘最大耗时（微秒）。
    pub parquet_write_us_max: u64,
    /// Parquet 写盘次数。
    pub parquet_writes: u64,
    /// 写盘平均耗时（微秒，派生值）。
    pub parquet_write_us_avg: f64,
    /// 本地风控拒绝笔数。
    pub risk_rejects: u64,
    /// 算法单累计发出的子单数。
    pub algo_children: u64,
    /// 实时 K 线落盘失败次数。
    pub live_bar_write_failures: u64,
    /// 告警 webhook 重试后仍发送失败的次数。
    pub webhook_failures: u64,
    /// 告警外发被丢弃的次数（队列已满或发送线程已退出）。
    pub webhook_dropped: u64,
}

/// 手搓原子计数器：桌面会话生命周期内 u64 不会溢出，无需衰减逻辑。
///
/// 通过 `Arc` 注入引擎 / 行情线程；`yixin_data::BarStore` 走全局注册表
/// （`install_global`），避免给数据层增加参数。
#[derive(Debug)]
pub struct RuntimeCounters {
    started: Instant,
    events_processed: AtomicU64,
    md_ticks: AtomicU64,
    loop_lag_ms_max: AtomicU64,
    parquet_write_us_total: AtomicU64,
    parquet_write_us_max: AtomicU64,
    parquet_writes: AtomicU64,
    risk_rejects: AtomicU64,
    algo_children: AtomicU64,
    live_bar_write_failures: AtomicU64,
    webhook_failures: AtomicU64,
    webhook_dropped: AtomicU64,
    /// 最近一次事件投递时刻（相对 `started` 的纳秒数）。
    last_delivery_ns: AtomicU64,
}

impl Default for RuntimeCounters {
    fn default() -> Self {
        Self::new()
    }
}

impl RuntimeCounters {
    pub fn new() -> Self {
        RuntimeCounters {
            started: Instant::now(),
            events_processed: AtomicU64::new(0),
            md_ticks: AtomicU64::new(0),
            loop_lag_ms_max: AtomicU64::new(0),
            parquet_write_us_total: AtomicU64::new(0),
            parquet_write_us_max: AtomicU64::new(0),
            parquet_writes: AtomicU64::new(0),
            risk_rejects: AtomicU64::new(0),
            algo_children: AtomicU64::new(0),
            live_bar_write_failures: AtomicU64::new(0),
            webhook_failures: AtomicU64::new(0),
            webhook_dropped: AtomicU64::new(0),
            last_delivery_ns: AtomicU64::new(0),
        }
    }

    fn now_ns(&self) -> u64 {
        self.started.elapsed().as_nanos().min(u64::MAX as u128) as u64
    }

    pub fn inc_events(&self) {
        self.events_processed.fetch_add(1, Ordering::Relaxed);
    }

    pub fn inc_md_ticks(&self) {
        self.md_ticks.fetch_add(1, Ordering::Relaxed);
    }

    pub fn inc_risk_rejects(&self) {
        self.risk_rejects.fetch_add(1, Ordering::Relaxed);
    }

    pub fn inc_algo_children(&self) {
        self.algo_children.fetch_add(1, Ordering::Relaxed);
    }

    /// 记录一次实时 K 线落盘失败。
    pub fn inc_live_bar_write_failures(&self) {
        self.live_bar_write_failures.fetch_add(1, Ordering::Relaxed);
    }

    /// 记录一次告警 webhook 发送失败（重试后仍失败计一次）。
    pub fn inc_webhook_failures(&self) {
        self.webhook_failures.fetch_add(1, Ordering::Relaxed);
    }

    /// 记录一次告警外发丢弃（队列满或发送线程退出）。
    pub fn inc_webhook_dropped(&self) {
        self.webhook_dropped.fetch_add(1, Ordering::Relaxed);
    }

    /// 记录事件投递时刻（生产者侧调用）。
    pub fn mark_delivery(&self) {
        self.last_delivery_ns
            .store(self.now_ns(), Ordering::Relaxed);
    }

    /// 记录处理时刻并更新最大间隔（消费者侧调用）。
    pub fn mark_processed(&self) {
        let delivered = self.last_delivery_ns.load(Ordering::Relaxed);
        if delivered == 0 {
            return;
        }
        let now = self.now_ns();
        let lag_ms = now.saturating_sub(delivered) / 1_000_000;
        self.loop_lag_ms_max.fetch_max(lag_ms, Ordering::Relaxed);
    }

    /// 记录一次 Parquet 写盘耗时。
    pub fn record_parquet_write_us(&self, us: u64) {
        self.parquet_writes.fetch_add(1, Ordering::Relaxed);
        self.parquet_write_us_total.fetch_add(us, Ordering::Relaxed);
        self.parquet_write_us_max.fetch_max(us, Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> RuntimeMetrics {
        let writes = self.parquet_writes.load(Ordering::Relaxed);
        let total = self.parquet_write_us_total.load(Ordering::Relaxed);
        RuntimeMetrics {
            events_processed: self.events_processed.load(Ordering::Relaxed),
            md_ticks: self.md_ticks.load(Ordering::Relaxed),
            loop_lag_ms_max: self.loop_lag_ms_max.load(Ordering::Relaxed),
            parquet_write_us_total: total,
            parquet_write_us_max: self.parquet_write_us_max.load(Ordering::Relaxed),
            parquet_writes: writes,
            parquet_write_us_avg: if writes > 0 {
                total as f64 / writes as f64
            } else {
                0.0
            },
            risk_rejects: self.risk_rejects.load(Ordering::Relaxed),
            algo_children: self.algo_children.load(Ordering::Relaxed),
            live_bar_write_failures: self.live_bar_write_failures.load(Ordering::Relaxed),
            webhook_failures: self.webhook_failures.load(Ordering::Relaxed),
            webhook_dropped: self.webhook_dropped.load(Ordering::Relaxed),
        }
    }
}

/// 全局计数器注册表：数据层等拿不到注入对象的模块从这里取。
static GLOBAL: OnceLock<Arc<RuntimeCounters>> = OnceLock::new();

/// 安装全局计数器（进程内只生效一次）。
pub fn install_global(counters: Arc<RuntimeCounters>) {
    let _ = GLOBAL.set(counters);
}

/// 取全局计数器；未安装时返回 `None`（CLI/测试场景）。
pub fn global_counters() -> Option<Arc<RuntimeCounters>> {
    GLOBAL.get().cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn health_overall_takes_worst_level() {
        let report = SystemHealth::from_checks(vec![
            HealthCheck {
                name: "a".into(),
                level: HealthLevel::Ok,
                detail: String::new(),
            },
            HealthCheck {
                name: "b".into(),
                level: HealthLevel::Error,
                detail: "只读".into(),
            },
            HealthCheck {
                name: "c".into(),
                level: HealthLevel::Warn,
                detail: String::new(),
            },
        ]);
        assert_eq!(report.overall, HealthLevel::Error);
        assert_eq!(report.checks.len(), 3);
        assert_eq!(
            SystemHealth::from_checks(Vec::new()).overall,
            HealthLevel::Ok
        );
    }

    #[test]
    fn counters_snapshot_derives_average() {
        let c = RuntimeCounters::new();
        c.inc_events();
        c.inc_md_ticks();
        c.record_parquet_write_us(100);
        c.record_parquet_write_us(300);
        let m = c.snapshot();
        assert_eq!(m.events_processed, 1);
        assert_eq!(m.md_ticks, 1);
        assert_eq!(m.parquet_writes, 2);
        assert_eq!(m.parquet_write_us_max, 300);
        assert!((m.parquet_write_us_avg - 200.0).abs() < 1e-9);
    }

    #[test]
    fn loop_lag_never_negative() {
        let c = RuntimeCounters::new();
        // 未投递时处理不产生记录。
        c.mark_processed();
        assert_eq!(c.snapshot().loop_lag_ms_max, 0);
        c.mark_delivery();
        c.mark_processed();
        assert!(c.snapshot().loop_lag_ms_max < 60_000);
    }
}
