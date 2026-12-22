//! 数据就绪度：回测、模拟盘开工前的统一口径。

use chrono::{NaiveDate, NaiveTime};
use yixin_core::InstrumentId;
use yixin_data::DataError;

use crate::dto::DatasetReadiness;
use crate::error::{AppError, AppResult};

use super::{DataService, parse_instrument, source_period_of};

impl DataService {
    /// 数据就绪度预检：回测、模拟盘开工前的统一口径。
    ///
    /// `level` 为 `error` 时不应继续（缺数据集、无 K 线、请求起点早于数据起点）；
    /// `warning` 表示可运行但结果会失真（尾部未更新、存在工作日缺口）。
    pub fn readiness(
        &self,
        instrument: &str,
        period: &str,
        from: Option<NaiveDate>,
        to: Option<NaiveDate>,
    ) -> AppResult<DatasetReadiness> {
        if let (Some(f), Some(t)) = (from, to) {
            if f > t {
                return Err(AppError::Invalid("起始日期不能晚于结束日期".into()));
            }
        }
        let id = parse_instrument(instrument)?;
        let period = period.trim();
        let source_period = source_period_of(period)?;
        if id.is_continuous() {
            let dir = self.store().dir_for(&id, source_period);
            if !dir.exists() {
                let mut report = self.continuous_readiness(&id, period, source_period, from, to)?;
                self.apply_audit_note(&mut report, from, to);
                return Ok(report);
            }
        }
        let index = match self.store().day_index_cached(&id, source_period) {
            Ok(index) => index,
            Err(DataError::MissingDir(_)) => {
                let mut report = missing_readiness(&id, period, source_period, from, to);
                self.apply_audit_note(&mut report, from, to);
                return Ok(report);
            }
            Err(e) => return Err(e.into()),
        };
        let mut report =
            readiness_from_index(&id, period, source_period, index, from, to, Vec::new());
        self.apply_audit_note(&mut report, from, to);
        Ok(report)
    }

    /// 主连就绪度：合并同品种各合约的交易日，按拼接后的覆盖区间判定。
    fn continuous_readiness(
        &self,
        id: &InstrumentId,
        period: &str,
        source_period: &str,
        from: Option<NaiveDate>,
        to: Option<NaiveDate>,
    ) -> AppResult<DatasetReadiness> {
        if source_period != "1d" {
            let mut report = missing_readiness(id, period, source_period, from, to);
            report.messages = vec![format!(
                "{id} 是主力连续代码，只支持 1d/1w/1M；分钟级请直接用具体合约"
            )];
            return Ok(report);
        }
        let contracts = self.contract_ids(id)?;
        if contracts.is_empty() {
            let mut report = missing_readiness(id, period, source_period, from, to);
            report.messages = vec![format!(
                "{id} 没有可拼接的同品种合约日线，请先导入具体合约（如 {}）",
                self.first_contract_hint(id)
            )];
            return Ok(report);
        }
        let store = self.store();
        let mut union = yixin_data::DayIndex::default();
        let mut usable = 0usize;
        for contract in &contracts {
            let Ok(index) = store.day_index_cached(contract, "1d") else {
                continue;
            };
            if index.bar_count == 0 {
                continue;
            }
            usable += 1;
            union.bar_count += index.bar_count;
            union.files += index.files;
            union.bytes += index.bytes;
            union.days.extend(index.days.iter().copied());
            union.first = match (union.first, index.first) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
            union.last = match (union.last, index.last) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (a, b) => a.or(b),
            };
            union.years.extend(index.years.iter().copied());
        }
        union.years.sort_unstable();
        union.years.dedup();
        if usable == 0 {
            let mut report = missing_readiness(id, period, source_period, from, to);
            report.messages = vec![format!("{id} 的同品种合约都没有有效日线，无法拼接主连")];
            return Ok(report);
        }
        let notes = vec![format!(
            "主连由 {usable} 个合约拼接（换月约 {} 次）：持仓不会自动平移，回测请核对换月处理",
            usable.saturating_sub(1)
        )];
        Ok(readiness_from_index(
            id,
            period,
            source_period,
            union,
            from,
            to,
            notes,
        ))
    }

    /// 批量就绪检查：任一数据集 `error` 时汇总成一条可读错误，供回测前置门禁使用。
    pub fn ensure_ready(
        &self,
        instruments: &[String],
        period: &str,
        from: Option<NaiveDate>,
        to: Option<NaiveDate>,
    ) -> AppResult<()> {
        let mut problems = Vec::new();
        for instrument in instruments {
            match self.readiness(instrument, period, from, to) {
                Ok(r) if r.level == "error" => problems.extend(r.messages),
                Ok(_) => {}
                Err(e) => problems.push(e.to_string()),
            }
        }
        if problems.is_empty() {
            Ok(())
        } else {
            Err(AppError::Config(format!(
                "数据就绪检查未通过：\n- {}",
                problems.join("\n- ")
            )))
        }
    }
}

/// 日线只显示日期，分钟线带上时分。
fn fmt_dt(dt: chrono::NaiveDateTime) -> String {
    if dt.time() == NaiveTime::MIN {
        dt.format("%Y-%m-%d").to_string()
    } else {
        dt.format("%Y-%m-%d %H:%M").to_string()
    }
}

/// 缺数据集 / 无法拼接时的就绪度报告。
fn missing_readiness(
    id: &InstrumentId,
    period: &str,
    source_period: &str,
    _from: Option<NaiveDate>,
    _to: Option<NaiveDate>,
) -> DatasetReadiness {
    DatasetReadiness {
        dataset: format!("{id}/{period}"),
        instrument: id.to_string(),
        name: String::new(),
        period: period.to_string(),
        source_period: source_period.to_string(),
        exists: false,
        bars: 0,
        trading_days: 0,
        first: None,
        last: None,
        gaps: 0,
        missing_weekdays: 0,
        covers_from: false,
        covers_to: false,
        level: "error".into(),
        messages: vec![format!(
            "{id} 缺少 {source_period} 数据（{period} 需要它），请先在数据管理导入、更新或生成"
        )],
    }
}

/// 由轻量索引生成就绪度：主连与具体合约共用同一口径。
fn readiness_from_index(
    id: &InstrumentId,
    period: &str,
    source_period: &str,
    index: yixin_data::DayIndex,
    from: Option<NaiveDate>,
    to: Option<NaiveDate>,
    mut messages: Vec<String>,
) -> DatasetReadiness {
    let dataset = format!("{id}/{period}");
    let coverage = index.coverage();
    let gaps = index.gaps();
    let (first, last) = (coverage.first, coverage.last);
    let covers_from = match (from, first) {
        (Some(f), Some(first)) => first.date() <= f,
        (Some(_), None) => false,
        (None, _) => true,
    };
    let covers_to = match (to, last) {
        (Some(t), Some(last)) => last.date() >= t,
        (Some(_), None) => false,
        (None, _) => true,
    };

    if coverage.bar_count == 0 {
        messages.push(format!("{dataset} 存在目录但没有有效 K 线，请重新导入"));
    }
    if let (Some(f), Some(first), false) = (from, first, covers_from) {
        messages.push(format!(
            "数据起始 {} 晚于请求起始 {f}，前段样本会缺失",
            fmt_dt(first)
        ));
    }
    if let (Some(t), Some(last), false) = (to, last, covers_to) {
        messages.push(format!(
            "数据截止 {} 早于请求结束 {t}，请在数据管理用「更新」补齐到最新",
            fmt_dt(last)
        ));
    }
    if let Some(gap) = gaps.first() {
        messages.push(format!(
            "有 {} 段连续缺失工作日（首个 {} ~ {}，按工作日统计未扣节假日）",
            gaps.len(),
            gap.from,
            gap.to
        ));
    } else if coverage.missing_weekdays > 0 {
        messages.push(format!(
            "缺失 {} 个工作日（未扣节假日）",
            coverage.missing_weekdays
        ));
    }

    let mut level = if coverage.bar_count == 0 || !covers_from {
        "error"
    } else if !covers_to || !gaps.is_empty() {
        "warning"
    } else {
        "ok"
    };
    // 主连拼接等口径提醒也必须被看见，不能让页面显示一个绿色的「已就绪」。
    if level == "ok" && !messages.is_empty() {
        level = "warning";
    }
    DatasetReadiness {
        dataset,
        instrument: id.to_string(),
        name: String::new(),
        period: period.to_string(),
        source_period: source_period.to_string(),
        exists: true,
        bars: coverage.bar_count,
        trading_days: coverage.trading_days,
        first: first.map(fmt_dt),
        last: last.map(fmt_dt),
        gaps: gaps.len(),
        missing_weekdays: coverage.missing_weekdays,
        covers_from,
        covers_to,
        level: level.into(),
        messages,
    }
}
