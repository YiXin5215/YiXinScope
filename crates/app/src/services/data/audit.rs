//! 历史数据审计：区间体检、tick 覆盖率与可疑数据旁路清单。
//!
//! 审计只**标记**问题（写入 `<数据目录>/audit/suspects.json`），绝不自动删除；
//! 清理必须显式执行 [`DataService::audit_clean`] 并二次确认。回测/回放前的
//! 就绪度检查会读取这份清单，命中请求区间时降级为 warning 并给出原因。

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use chrono::{Datelike, NaiveDate, Weekday};
use serde::{Deserialize, Serialize};
use yixin_core::InstrumentId;
use yixin_data::{DataError, QualityReport, TickRecorder, validate_bars};

use crate::dto::{AuditCleanReport, DataAuditReport, DataAuditSuspect, TickCoverage};
use crate::error::AppResult;

use super::DataService;

/// 旁路清单的当前结构版本。
const MANIFEST_VERSION: u32 = 1;

/// 旁路清单：审计结论的落盘形态，回测前置检查直接读它。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct SuspectManifest {
    version: u32,
    /// 最近一次审计的时间区间。
    from: Option<String>,
    to: Option<String>,
    suspects: Vec<DataAuditSuspect>,
}

impl DataService {
    /// 按交易日区间审计 1m 数据。
    ///
    /// - 质量规则复用 [`validate_bars`]，有 Error 或非 `zero_volume` 类噪声的
    ///   Warning 都算可疑（可疑数据只标记，不删除）；
    /// - 同时输出 tick 覆盖率：区分「无 bar 有 tick」与「两者皆无」；
    /// - 结论写入旁路清单，供回测/回放前提示。
    pub fn audit(
        &self,
        from: Option<NaiveDate>,
        to: Option<NaiveDate>,
    ) -> AppResult<DataAuditReport> {
        if let (Some(f), Some(t)) = (from, to) {
            if f > t {
                return Err(crate::error::AppError::Invalid(
                    "起始日期不能晚于结束日期".into(),
                ));
            }
        }
        let store = self.store();
        let mut report = DataAuditReport {
            from: from.map(|d| d.to_string()),
            to: to.map(|d| d.to_string()),
            ..DataAuditReport::default()
        };

        // 1) 逐个 1m 数据集做质量体检。
        for dataset in self.datasets()? {
            let Some((instrument, period)) = dataset.split_once('/') else {
                report.skipped += 1;
                continue;
            };
            if period != "1m" {
                continue;
            }
            let id: InstrumentId = match instrument.parse() {
                Ok(id) => id,
                Err(_) => {
                    report.skipped += 1;
                    continue;
                }
            };
            let bars = match store.load(&id, period, from, to) {
                Ok(bars) => bars,
                Err(DataError::MissingDir(_)) => continue,
                Err(e) => {
                    tracing::warn!(dataset = %dataset, error = %e, "审计读取失败，已跳过");
                    report.skipped += 1;
                    continue;
                }
            };
            if bars.is_empty() {
                continue;
            }
            report.scanned += 1;
            let quality = validate_bars(dataset.clone(), &bars);
            if let Some(suspect) = suspect_of(&dataset, &id, &quality, &bars) {
                report.suspects.push(suspect);
            }
        }

        // 2) tick 覆盖率：按合约对比 1m 与 tick 的交易日集合。
        report.coverage = self.tick_coverage(from, to)?;

        // 3) 旁路清单：始终覆盖写入，审计结果为空也要清掉旧标记。
        let manifest = SuspectManifest {
            version: MANIFEST_VERSION,
            from: report.from.clone(),
            to: report.to.clone(),
            suspects: report.suspects.clone(),
        };
        let path = self.suspect_manifest_path();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&path, serde_json::to_vec_pretty(&manifest)?)?;
        report.manifest = Some(path.display().to_string());

        if report.suspects.is_empty() {
            report
                .messages
                .push("未发现可疑数据集；回测前置检查不会提示数据风险".into());
        } else {
            report.messages.push(format!(
                "{} 个数据集被标记为可疑（仅标记未删除）。确认后用 `yixin-scope data audit --clean` 预览、再 `--yes` 执行清理",
                report.suspects.len()
            ));
        }
        Ok(report)
    }

    /// 清理旁路清单中的可疑区间。
    ///
    /// `dry_run` 只统计影响；真正删除时必须由调用方完成二次确认。只删除清单里
    /// 记录的 1m 区间，不动其他周期与 tick。
    pub fn audit_clean(&self, dry_run: bool) -> AppResult<AuditCleanReport> {
        let manifest = self.suspect_manifest();
        let store = self.store();
        let mut report = AuditCleanReport {
            dry_run,
            ..AuditCleanReport::default()
        };
        for suspect in manifest.suspects {
            let id: InstrumentId = match suspect.instrument.parse() {
                Ok(id) => id,
                Err(_) => continue,
            };
            let from = parse_day(&suspect.from);
            let to = parse_day(&suspect.to);
            match store.delete_range(&id, &suspect.period, from, to, dry_run) {
                Ok(stat) => {
                    report.datasets += 1;
                    report.bars_removed += stat.bars_removed;
                    report.items.push(format!(
                        "{}/{} {} ~ {}：{} 根",
                        suspect.instrument,
                        suspect.period,
                        suspect.from.as_deref().unwrap_or("起始"),
                        suspect.to.as_deref().unwrap_or("结束"),
                        stat.bars_removed
                    ));
                }
                Err(e) => report.items.push(format!(
                    "{}/{} 删除失败：{e}",
                    suspect.instrument, suspect.period
                )),
            }
        }
        if !dry_run && report.datasets > 0 {
            // 数据已删除，旧标记随之失效。
            let empty = SuspectManifest {
                version: MANIFEST_VERSION,
                ..SuspectManifest::default()
            };
            if let Ok(bytes) = serde_json::to_vec_pretty(&empty) {
                // 清空失败不能静默：否则下次启动还会提示同一批已处理的数据可疑。
                if let Err(e) = std::fs::write(self.suspect_manifest_path(), bytes) {
                    tracing::warn!(error = %e, "清空可疑数据清单失败");
                }
            }
        }
        Ok(report)
    }

    /// 旁路清单路径。
    pub fn suspect_manifest_path(&self) -> PathBuf {
        self.data_root.join("audit").join("suspects.json")
    }

    /// tick 覆盖率：每合约一行。
    fn tick_coverage(
        &self,
        from: Option<NaiveDate>,
        to: Option<NaiveDate>,
    ) -> AppResult<Vec<TickCoverage>> {
        let store = self.store();
        let recorder = TickRecorder::new(self.tick_root());
        // 合约 → tick 覆盖的交易日。
        let mut tick_days: BTreeMap<String, BTreeSet<NaiveDate>> = BTreeMap::new();
        for stat in recorder.stats()? {
            if from.is_some_and(|f| stat.day < f) || to.is_some_and(|t| stat.day > t) {
                continue;
            }
            tick_days
                .entry(stat.instrument)
                .or_default()
                .insert(stat.day);
        }

        let mut rows = Vec::new();
        for dataset in self.datasets()? {
            let Some((instrument, period)) = dataset.split_once('/') else {
                continue;
            };
            if period != "1m" {
                continue;
            }
            let id: InstrumentId = match instrument.parse() {
                Ok(id) => id,
                Err(_) => continue,
            };
            let bar_days: BTreeSet<NaiveDate> = match store.day_index_cached(&id, period) {
                Ok(index) => index
                    .days
                    .into_iter()
                    .filter(|d| in_range(*d, from, to))
                    .collect(),
                Err(_) => BTreeSet::new(),
            };
            let ticks = tick_days.remove(&id.to_string()).unwrap_or_default();
            if bar_days.is_empty() && ticks.is_empty() {
                continue;
            }
            let weekdays = weekdays_between(
                from.or_else(|| bar_days.first().copied()),
                to.or_else(|| bar_days.last().copied()),
            );
            let empty_days: Vec<String> = weekdays
                .into_iter()
                .filter(|d| !bar_days.contains(d) && !ticks.contains(d))
                .map(|d| d.to_string())
                .collect();
            rows.push(TickCoverage {
                instrument: id.to_string(),
                bar_days: bar_days.len(),
                tick_days: ticks.len(),
                bar_without_tick: bar_days.difference(&ticks).count(),
                tick_without_bar: ticks.difference(&bar_days).map(|d| d.to_string()).collect(),
                empty_days,
            });
        }
        // 只有 tick、完全没有 1m 数据集的合约也要暴露出来。
        for (instrument, days) in tick_days {
            rows.push(TickCoverage {
                instrument,
                bar_days: 0,
                tick_days: days.len(),
                bar_without_tick: 0,
                tick_without_bar: days.iter().map(|d| d.to_string()).collect(),
                empty_days: Vec::new(),
            });
        }
        rows.sort_by(|a, b| a.instrument.cmp(&b.instrument));
        Ok(rows)
    }

    /// 读取旁路清单；文件缺失或损坏时退化为空清单（不阻断回测）。
    fn suspect_manifest(&self) -> SuspectManifest {
        let path = self.suspect_manifest_path();
        let Ok(bytes) = std::fs::read(&path) else {
            return SuspectManifest::default();
        };
        match serde_json::from_slice::<SuspectManifest>(&bytes) {
            Ok(mut manifest) => {
                if manifest.version != MANIFEST_VERSION {
                    tracing::warn!(version = manifest.version, "旁路清单版本不匹配，已忽略");
                    manifest.suspects.clear();
                }
                manifest
            }
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e, "旁路清单解析失败，按无标记处理");
                SuspectManifest::default()
            }
        }
    }

    /// 把旁路清单命中的提示写进就绪度报告；命中时至少降级为 warning。
    pub(super) fn apply_audit_note(
        &self,
        report: &mut crate::dto::DatasetReadiness,
        from: Option<NaiveDate>,
        to: Option<NaiveDate>,
    ) {
        let manifest = self.suspect_manifest();
        let hit: Vec<&DataAuditSuspect> = manifest
            .suspects
            .iter()
            .filter(|s| s.instrument == report.instrument)
            .filter(|s| overlaps(&s.from, &s.to, from, to))
            .collect();
        if hit.is_empty() {
            return;
        }
        let codes: BTreeSet<&str> = hit
            .iter()
            .flat_map(|s| s.codes.iter().map(String::as_str))
            .collect();
        report.messages.push(format!(
            "该区间数据被审计标记为可疑（{}）：回测结论可能受数据缺陷影响，详见 `yixin-scope data audit`",
            codes.into_iter().collect::<Vec<_>>().join(", ")
        ));
        if report.level == "ok" {
            report.level = "warning".into();
        }
    }
}

/// 质量报告 → 可疑条目：`zero_volume` 单独出现时视为可接受噪声（停牌/夜盘冷清），
/// 其余 Warning 与全部 Error 都要标记。
fn suspect_of(
    dataset: &str,
    id: &InstrumentId,
    quality: &QualityReport,
    bars: &[yixin_core::Bar],
) -> Option<DataAuditSuspect> {
    use yixin_data::Severity;
    let blocking = quality.issues.iter().any(|i| {
        i.severity == Severity::Error
            || (i.severity == Severity::Warning && i.code != "zero_volume")
    });
    if !blocking {
        return None;
    }
    let mut codes: Vec<String> = quality.issues.iter().map(|i| i.code.clone()).collect();
    codes.sort();
    codes.dedup();
    Some(DataAuditSuspect {
        dataset: dataset.to_string(),
        instrument: id.to_string(),
        period: "1m".into(),
        bars: quality.rows,
        trading_days: quality.trading_days,
        errors: quality.error_count(),
        warnings: quality.warning_count(),
        codes,
        issues: quality
            .issues
            .iter()
            .take(5)
            .map(|i| i.detail.clone())
            .collect(),
        from: bars
            .iter()
            .map(|b| b.trading_day)
            .min()
            .map(|d| d.to_string()),
        to: bars
            .iter()
            .map(|b| b.trading_day)
            .max()
            .map(|d| d.to_string()),
    })
}

fn parse_day(raw: &Option<String>) -> Option<NaiveDate> {
    raw.as_deref().and_then(|s| s.parse().ok())
}

fn in_range(day: NaiveDate, from: Option<NaiveDate>, to: Option<NaiveDate>) -> bool {
    from.map(|f| day >= f).unwrap_or(true) && to.map(|t| day <= t).unwrap_or(true)
}

/// 可疑区间与请求区间是否相交；任一侧无界视为相交。
fn overlaps(
    suspect_from: &Option<String>,
    suspect_to: &Option<String>,
    from: Option<NaiveDate>,
    to: Option<NaiveDate>,
) -> bool {
    let sf = parse_day(suspect_from);
    let st = parse_day(suspect_to);
    if let (Some(lower), Some(sf)) = (to, sf) {
        if lower < sf {
            return false;
        }
    }
    if let (Some(upper), Some(st)) = (from, st) {
        if upper > st {
            return false;
        }
    }
    true
}

/// 区间内的工作日（不含周末；未扣节假日，与现有缺口统计口径一致）。
fn weekdays_between(from: Option<NaiveDate>, to: Option<NaiveDate>) -> Vec<NaiveDate> {
    let (Some(from), Some(to)) = (from, to) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut day = from;
    while day <= to {
        if !matches!(day.weekday(), Weekday::Sat | Weekday::Sun) {
            out.push(day);
        }
        let Some(next) = day.succ_opt() else {
            break;
        };
        day = next;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    use yixin_core::{Bar, Price, Tick};
    use yixin_data::InstrumentSpecs;

    use crate::config::AppConfig;
    use crate::paths::AppPaths;

    fn service(root: &std::path::Path) -> DataService {
        DataService::new(
            AppPaths::new(root),
            &AppConfig::default(),
            Arc::new(InstrumentSpecs::new()),
        )
    }

    fn day(d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 11, d).unwrap()
    }

    fn bar(id: &InstrumentId, d: NaiveDate, hour: u32) -> Bar {
        Bar::new(
            id.clone(),
            d,
            d.and_hms_opt(hour, 0, 0).unwrap(),
            Price(3000),
            Price(3005),
            Price(2995),
            Price(3000),
            10,
            100,
        )
    }

    fn tick(id: &InstrumentId, d: NaiveDate) -> Tick {
        Tick {
            instrument: id.clone(),
            trading_day: d,
            dt: d.and_hms_opt(9, 0, 1).unwrap(),
            last: Price(3000),
            open: Price(3000),
            high: Price(3001),
            low: Price(2999),
            pre_close: Price(3000),
            volume: 10,
            open_interest: 100,
            bid1: None,
            ask1: None,
            limit_up: None,
            limit_down: None,
            bids: Vec::new(),
            asks: Vec::new(),
        }
    }

    #[test]
    fn audit_flags_suspects_writes_manifest_and_warns_readiness() {
        let tmp = tempfile::tempdir().unwrap();
        let svc = service(tmp.path());
        let id: InstrumentId = "rb2601".parse().unwrap();
        let days = [day(12), day(13), day(16)];
        let mut bars: Vec<Bar> = days.iter().map(|d| bar(&id, *d, 9)).collect();
        // 非法 OHLC：high 低于 low，属于必须标记的错误。
        let mut bad = bar(&id, day(16), 10);
        bad.high = Price(2990);
        bars.push(bad);
        svc.store().append(&id, "1m", &bars).unwrap();

        // tick 只覆盖 11-17：属于「无 bar 有 tick」；11-18 两者皆无。
        let mut rec = TickRecorder::new(svc.tick_root());
        rec.push(tick(&id, day(17)));
        rec.flush().unwrap();

        let report = svc.audit(Some(day(12)), Some(day(18))).unwrap();
        assert_eq!(report.scanned, 1);
        assert_eq!(report.suspects.len(), 1, "非法 OHLC 应被标记");
        let suspect = &report.suspects[0];
        assert_eq!(suspect.dataset, "SHFE.rb2601/1m");
        assert!(suspect.codes.contains(&"invalid_ohlc".to_string()));
        assert_eq!(suspect.from.as_deref(), Some("2026-11-12"));
        assert_eq!(suspect.to.as_deref(), Some("2026-11-16"));
        assert!(
            report
                .manifest
                .as_deref()
                .unwrap()
                .ends_with("suspects.json")
        );
        assert!(svc.suspect_manifest_path().is_file(), "旁路清单应落盘");

        let row = &report.coverage[0];
        assert_eq!(row.instrument, "SHFE.rb2601");
        assert_eq!(row.bar_days, 3);
        assert_eq!(row.tick_days, 1);
        assert_eq!(row.bar_without_tick, 3);
        assert_eq!(row.tick_without_bar, vec!["2026-11-17".to_string()]);
        assert_eq!(
            row.empty_days,
            vec!["2026-11-18".to_string()],
            "区间内既无 bar 也无 tick 的工作日要单列"
        );

        // 就绪度命中可疑区间：降级为 warning 并给出原因。
        let ready = svc
            .readiness("rb2601", "1m", Some(day(12)), Some(day(16)))
            .unwrap();
        assert_eq!(ready.level, "warning");
        assert!(ready.messages.iter().any(|m| m.contains("审计")));

        // 区间不相交时不提示。
        let other = svc
            .readiness("rb2601", "1m", Some(day(19)), Some(day(19)))
            .unwrap();
        assert!(!other.messages.iter().any(|m| m.contains("审计")));
    }

    #[test]
    fn audit_clean_previews_then_removes_only_flagged_range() {
        let tmp = tempfile::tempdir().unwrap();
        let svc = service(tmp.path());
        let id: InstrumentId = "rb2601".parse().unwrap();
        let mut bars = vec![
            bar(&id, day(12), 9),
            bar(&id, day(12), 10),
            bar(&id, day(13), 9),
        ];
        bars[1].high = Price(2990);
        svc.store().append(&id, "1m", &bars).unwrap();
        svc.audit(None, None).unwrap();

        let preview = svc.audit_clean(true).unwrap();
        assert!(preview.dry_run);
        assert_eq!(preview.bars_removed, 3, "预览只统计不删除");
        assert_eq!(svc.store().load(&id, "1m", None, None).unwrap().len(), 3);

        let applied = svc.audit_clean(false).unwrap();
        assert!(!applied.dry_run);
        assert_eq!(applied.bars_removed, 3);
        // 全部删除后数据集目录会被回收，读取表现为 MissingDir。
        let left = svc.store().load(&id, "1m", None, None);
        assert!(matches!(left, Err(DataError::MissingDir(_))));
        // 清理后清单被清空，下一次审计不会重复提示。
        let again = svc.audit(None, None).unwrap();
        assert!(again.suspects.is_empty());
    }

    #[test]
    fn audit_rejects_reversed_range_and_tolerates_empty_store() {
        let tmp = tempfile::tempdir().unwrap();
        let svc = service(tmp.path());
        assert!(svc.audit(Some(day(18)), Some(day(12))).is_err());
        let report = svc.audit(None, None).unwrap();
        assert_eq!(report.scanned, 0);
        assert!(report.suspects.is_empty());
        assert!(report.coverage.is_empty());
    }
}
