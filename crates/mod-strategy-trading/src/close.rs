//! 平仓计划：按持仓与交易所规则生成平仓腿。
//!
//! 从壳层下沉的业务规则：今/昨仓拆分、数量校验与口径检查都在这里完成，
//! 壳层只负责解析不可信的字符串输入再调用。规则本体在
//! [`yixin_core::InstrumentId::splits_close_offsets`]。

use yixin_scope_app::error::{AppError, AppResult};
use yixin_core::{Offset, Position};

/// 按持仓与口径生成平仓腿（手数 + 开平标志）。
///
/// `requested` 为 `None` 表示自动：上期所/能源中心先平今再平昨，其余交易所用 `Close`。
pub fn close_legs(
    position: &Position,
    qty: Option<i64>,
    requested: Option<Offset>,
) -> AppResult<Vec<(i64, Offset)>> {
    let total = position.qty();
    if total <= 0 {
        return Ok(Vec::new());
    }
    if qty.is_some_and(|q| q <= 0) {
        return Err(AppError::Invalid("平仓数量必须大于 0".into()));
    }
    let is_shfe = position.instrument.splits_close_offsets();
    match requested {
        Some(Offset::CloseToday) | Some(Offset::CloseYesterday) => {
            if !is_shfe {
                return Err(AppError::Invalid(format!(
                    "{} 不支持指定平今/平昨，请使用自动口径",
                    position.instrument
                )));
            }
            let (available, offset, label) = if matches!(requested, Some(Offset::CloseToday)) {
                (position.today_qty, Offset::CloseToday, "今")
            } else {
                (position.yesterday_qty, Offset::CloseYesterday, "昨")
            };
            if available <= 0 {
                return Err(AppError::Invalid(format!(
                    "{} 没有可平{label}仓",
                    position.instrument
                )));
            }
            let n = qty.unwrap_or(available);
            if n > available {
                return Err(AppError::Invalid(format!(
                    "{} 平{label}仓数量 {n} 超过可平 {available} 手",
                    position.instrument
                )));
            }
            Ok(vec![(n, offset)])
        }
        None => {
            if let Some(q) = qty {
                if q > total {
                    return Err(AppError::Invalid(format!(
                        "{} 平仓数量 {q} 超过可平 {total} 手",
                        position.instrument
                    )));
                }
            }
            let want = qty.unwrap_or(total);
            if is_shfe {
                let mut legs = Vec::new();
                let mut left = want;
                let today = left.min(position.today_qty);
                if today > 0 {
                    legs.push((today, Offset::CloseToday));
                    left -= today;
                }
                let yesterday = left.min(position.yesterday_qty);
                if yesterday > 0 {
                    legs.push((yesterday, Offset::CloseYesterday));
                }
                Ok(legs)
            } else {
                Ok(vec![(want, Offset::Close)])
            }
        }
        Some(other) => Err(AppError::Invalid(format!(
            "不支持的平仓口径: {}",
            other.as_str()
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn position(instrument: &str, today: i64, yesterday: i64) -> Position {
        let mut p = Position::new(instrument.parse().unwrap(), yixin_core::Side::Long);
        p.today_qty = today;
        p.yesterday_qty = yesterday;
        p
    }

    #[test]
    fn shfe_splits_into_today_and_yesterday() {
        let p = position("SHFE.rb2601", 2, 3);
        assert_eq!(
            close_legs(&p, None, None).unwrap(),
            vec![(2, Offset::CloseToday), (3, Offset::CloseYesterday)]
        );
        // 只平 3 手：先吃掉今仓 2 手，再平昨仓 1 手。
        assert_eq!(
            close_legs(&p, Some(3), None).unwrap(),
            vec![(2, Offset::CloseToday), (1, Offset::CloseYesterday)]
        );
    }

    #[test]
    fn other_exchanges_use_plain_close() {
        let p = position("CFFEX.IF2611", 2, 3);
        assert_eq!(
            close_legs(&p, None, None).unwrap(),
            vec![(5, Offset::Close)]
        );
        // 非上期所不允许指定平今。
        assert!(close_legs(&p, None, Some(Offset::CloseToday)).is_err());
    }

    #[test]
    fn quantity_overflow_is_rejected() {
        let p = position("SHFE.rb2601", 1, 1);
        assert!(close_legs(&p, Some(5), None).is_err());
        // 昨仓只有 1 手，指定平昨 2 手必须拒绝。
        assert!(close_legs(&p, Some(2), Some(Offset::CloseYesterday)).is_err());
        assert!(close_legs(&p, Some(0), None).is_err());
    }
}
