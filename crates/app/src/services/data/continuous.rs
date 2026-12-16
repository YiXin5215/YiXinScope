//! 主力连续拼接：同品种具体合约日线 → 主连序列。

use chrono::{Duration, NaiveDate};
use yixin_core::{Bar, InstrumentId};

use crate::error::{AppError, AppResult};

use super::{DataService, load_or_empty, no_data_error, retain_range, source_period_of};

impl DataService {
    /// 主连：拼接同品种具体合约的日线（保留真实跳空，换月事件不在此处落地）。
    ///
    /// 分钟级主连没有唯一口径（同一交易日多合约同时存在），不在这里臆造，
    /// 直接拒绝并提示改用具体合约。
    pub(super) fn continuous_bars(
        &self,
        id: &InstrumentId,
        period: &str,
        from: Option<NaiveDate>,
        to: Option<NaiveDate>,
        limit: Option<usize>,
    ) -> AppResult<Vec<Bar>> {
        let source_period = source_period_of(period)?;
        if source_period != "1d" {
            return Err(AppError::Invalid(format!(
                "{id} 是主力连续代码，只支持 1d/1w/1M；分钟级请直接用具体合约（如 {}）",
                self.first_contract_hint(id)
            )));
        }
        // 直接拼接：保留真实跳空，避免回测把换月缺口当成盈利。
        let mut bars = self
            .continuous_result(id, from, to, yixin_data::AdjustMode::None)?
            .bars;
        if period == "1w" || period == "1M" {
            bars = yixin_data::aggregate_daily_bars(&bars, period)?;
        }
        retain_range(&mut bars, from, to);
        if let Some(l) = limit {
            if bars.len() > l {
                bars.drain(..bars.len() - l);
            }
        }
        if bars.is_empty() {
            return Err(no_data_error(&id.to_string(), period));
        }
        Ok(bars)
    }

    /// 主连拼接的完整结果（已接入 [`yixin_data::stitch_continuous`]）。
    pub fn continuous_result(
        &self,
        base: &InstrumentId,
        from: Option<NaiveDate>,
        to: Option<NaiveDate>,
        adjust: yixin_data::AdjustMode,
    ) -> AppResult<yixin_data::ContinuousResult> {
        if !base.is_continuous() {
            return Err(AppError::Invalid(format!("{base} 不是主力连续代码")));
        }
        let contracts = self.contract_ids(base)?;
        if contracts.is_empty() {
            return Err(AppError::Config(format!(
                "{base} 没有可拼接的具体合约日线，请先导入同品种合约（如 {}）数据",
                self.first_contract_hint(base)
            )));
        }
        let store = self.store();
        // 换月需要换月前的主力，向前多取一段，避免首个交易日无合约可用。
        let load_from = from.map(|d| d - Duration::days(120));
        let mut series = Vec::new();
        for contract in contracts {
            let bars = load_or_empty(&store, &contract, "1d", load_from, to)?;
            if bars.is_empty() {
                continue;
            }
            series.push(yixin_data::ContractSeries {
                instrument: contract,
                bars,
            });
        }
        if series.is_empty() {
            return Err(AppError::Config(format!(
                "{base} 的同品种合约都没有日线数据，无法拼接主连"
            )));
        }
        Ok(yixin_data::stitch_continuous(&series, adjust, 2)?)
    }

    /// 同交易所、同品种的具体合约（已有 1d 目录），按合约代码排序。
    pub fn contract_ids(&self, base: &InstrumentId) -> AppResult<Vec<InstrumentId>> {
        let bars_root = self.data_root.join("bars");
        let mut out = Vec::new();
        if !bars_root.is_dir() {
            return Ok(out);
        }
        for entry in std::fs::read_dir(&bars_root)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            let Ok(id) = name.parse::<InstrumentId>() else {
                continue;
            };
            if id.is_continuous()
                || id.product() != base.product()
                || id.exchange() != base.exchange()
            {
                continue;
            }
            if !entry.path().join("1d").is_dir() {
                continue;
            }
            out.push(id);
        }
        out.sort();
        Ok(out)
    }

    /// 主连提示里用的具体合约样例：优先用磁盘上已有的合约。
    pub(super) fn first_contract_hint(&self, base: &InstrumentId) -> String {
        if let Ok(ids) = self.contract_ids(base) {
            if let Some(first) = ids.first() {
                return first.to_string();
            }
        }
        let year = chrono::Utc::now().format("%y").to_string();
        format!("{}{year}01", base.product())
    }
}
