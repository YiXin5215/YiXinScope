//! 行情导出：CSV / Parquet。

use std::path::Path;

use chrono::NaiveDate;
use yixin_core::{Bar, InstrumentId, Price};

use crate::dto::ExportReport;
use crate::error::{AppError, AppResult};

use super::{DataService, parse_instrument};

impl DataService {
    /// 导出数据集为 CSV / Parquet 文件。
    ///
    /// `format` 取 `csv` 或 `parquet`；周期支持所有 [`Self::bars_for`] 支持的周期
    /// （1m/1d 直接读盘，5m/15m/1h/1w/1M 实时合成）。`from`/`to` 为交易日区间，
    /// 可省。`path` 缺省写入 `output/export/` 并按数据集与区间自动命名。
    pub fn export_dataset(
        &self,
        instrument: &str,
        period: &str,
        format: &str,
        from: Option<NaiveDate>,
        to: Option<NaiveDate>,
        path: Option<&Path>,
    ) -> AppResult<ExportReport> {
        if let (Some(f), Some(t)) = (from, to) {
            if f > t {
                return Err(AppError::Invalid("起始日期不能晚于结束日期".into()));
            }
        }
        let format = format.trim().to_ascii_lowercase();
        if format != "csv" && format != "parquet" {
            return Err(AppError::Invalid(format!(
                "不支持的导出格式 {format}（仅支持 csv / parquet）"
            )));
        }
        let id = parse_instrument(instrument)?;
        let bars = self.bars_for(instrument, period, from, to, None)?;
        let tick = self.specs.tick_size(&id);

        let target = match path {
            Some(p) => p.to_path_buf(),
            None => {
                let name = export_file_name(&id, period, from, to, &format);
                self.paths.output_dir().join("export").join(name)
            }
        };
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }

        let written = if format == "parquet" {
            self.store().export_parquet(&bars, &target)?;
            bars.len()
        } else {
            write_bars_csv(&target, &bars, period, tick)?
        };
        let bytes = std::fs::metadata(&target).map(|m| m.len()).unwrap_or(0);
        let fmt = |dt: chrono::NaiveDateTime| dt.format("%Y-%m-%d %H:%M").to_string();
        tracing::info!(
            instrument = %id,
            period,
            format,
            bars = written,
            path = %target.display(),
            "数据集已导出"
        );
        Ok(ExportReport {
            dataset: format!("{id}/{period}"),
            format,
            path: target.display().to_string(),
            bars: written,
            bytes,
            first: bars.first().map(|b| fmt(b.dt)),
            last: bars.last().map(|b| fmt(b.dt)),
        })
    }
}

/// 导出文件名：`<instrument>_<period>_<from>_<to>.<ext>`，区间缺省记为 all。
fn export_file_name(
    id: &InstrumentId,
    period: &str,
    from: Option<NaiveDate>,
    to: Option<NaiveDate>,
    format: &str,
) -> String {
    let seg = |d: Option<NaiveDate>| {
        d.map(|d| d.format("%Y%m%d").to_string())
            .unwrap_or_else(|| "all".into())
    };
    format!("{}_{}_{}_{}.{}", id, period, seg(from), seg(to), format)
}

/// 写 CSV：日线用 `date` 头、其余周期用 `datetime` 头，价格按最小变动价位转真实报价。
///
/// 文件带 UTF-8 BOM，Excel 直接打开不乱码；表头与导入格式兼容，
/// 导出的文件可直接再导入（roundtrip）。涨跌停列为内部撮合信息，不导出。
fn write_bars_csv(path: &Path, bars: &[Bar], period: &str, tick: f64) -> AppResult<usize> {
    // `writeln!` 到 String 走 fmt::Write，写文件走 io::Write。
    use std::fmt::Write as _;
    use std::io::Write as _;
    let daily = period == "1d";
    let mut out = String::new();
    if daily {
        out.push_str("date,open,high,low,close,volume,open_interest\n");
    } else {
        out.push_str("datetime,open,high,low,close,volume,open_interest\n");
    }
    let px = |p: Price| format!("{}", p.to_f64(tick));
    for b in bars {
        if daily {
            let _ = writeln!(
                out,
                "{},{},{},{},{},{},{}",
                b.dt.format("%Y-%m-%d"),
                px(b.open),
                px(b.high),
                px(b.low),
                px(b.close),
                b.volume,
                b.open_interest
            );
        } else {
            let _ = writeln!(
                out,
                "{},{},{},{},{},{},{}",
                b.dt.format("%Y-%m-%d %H:%M:%S"),
                px(b.open),
                px(b.high),
                px(b.low),
                px(b.close),
                b.volume,
                b.open_interest
            );
        }
    }
    let mut file = std::fs::File::create(path)?;
    file.write_all("\u{feff}".as_bytes())?;
    file.write_all(out.as_bytes())?;
    Ok(bars.len())
}
