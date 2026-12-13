//! 品种信息：品种参数与基本面的查看与保存。

use serde::{Deserialize, Serialize};
use tauri::State;
use yixin_core::{CommissionRate, InstrumentId, InstrumentSpec, Session};
use yixin_data::{InstrumentSpecs, ProductInfo, ProductInfos};

use crate::state::{err, AppState};

#[derive(Serialize, ts_rs::TS)]
pub(crate) struct ProductView {
    /// 品种代码，如 `rb`。
    code: String,
    name: String,
    exchange: String,
    tick_size: f64,
    multiplier: i64,
    margin_rate: f64,
    price_limit_pct: f64,
    commission_open: CommissionRate,
    commission_close: CommissionRate,
    commission_close_today: Option<CommissionRate>,
    session: Vec<String>,
    category: String,
    quote_unit: String,
    contract_months: String,
    last_trading_day: String,
    delivery: String,
    description: String,
}

#[derive(Deserialize)]
pub(crate) struct ProductInput {
    code: String,
    #[serde(default)]
    name: String,
    tick_size: f64,
    multiplier: i64,
    margin_rate: f64,
    #[serde(default)]
    price_limit_pct: f64,
    commission_open: CommissionRate,
    commission_close: CommissionRate,
    #[serde(default)]
    commission_close_today: Option<CommissionRate>,
    #[serde(default)]
    session: Vec<String>,
    #[serde(default)]
    category: String,
    #[serde(default)]
    quote_unit: String,
    #[serde(default)]
    contract_months: String,
    #[serde(default)]
    last_trading_day: String,
    #[serde(default)]
    delivery: String,
    #[serde(default)]
    description: String,
}

fn product_view(spec: &InstrumentSpec, info: Option<&ProductInfo>) -> ProductView {
    let empty = ProductInfo::default();
    let info = info.unwrap_or(&empty);
    ProductView {
        code: spec.id.product(),
        name: spec.name.clone(),
        exchange: spec.id.exchange().to_string(),
        tick_size: spec.tick_size,
        multiplier: spec.multiplier,
        margin_rate: spec.margin_rate,
        price_limit_pct: spec.price_limit_pct,
        commission_open: spec.commission_open,
        commission_close: spec.commission_close,
        commission_close_today: spec.commission_close_today,
        session: spec.session.iter().map(|s| s.to_string()).collect(),
        category: info.category.clone(),
        quote_unit: info.quote_unit.clone(),
        contract_months: info.contract_months.clone(),
        last_trading_day: info.last_trading_day.clone(),
        delivery: info.delivery.clone(),
        description: info.description.clone(),
    }
}

fn products_of(state: &AppState) -> Result<Vec<ProductView>, String> {
    let infos =
        ProductInfos::load_or_default(state.paths.config_file("products.toml")).map_err(err)?;
    Ok(state
        .specs()
        .all()
        .iter()
        .map(|spec| product_view(spec, infos.get(&spec.id.product())))
        .collect())
}

#[tauri::command]
pub(crate) fn list_products(state: State<'_, AppState>) -> Result<Vec<ProductView>, String> {
    products_of(&state)
}

fn check_rate(name: &str, rate: &CommissionRate) -> Result<(), String> {
    let value = match rate {
        CommissionRate::Ratio(r) => *r,
        CommissionRate::PerLot { per_lot } => *per_lot,
    };
    if !value.is_finite() || value < 0.0 {
        return Err(format!("{name}费率非法: {value}"));
    }
    Ok(())
}

/// 保存品种信息：合约参数与费率写入 `instruments.toml`（并同步到该品种的具体合约），
/// 基本面写入 `products.toml`；返回最新品种列表。
#[tauri::command]
pub(crate) fn save_product(
    state: State<'_, AppState>,
    product: ProductInput,
) -> Result<Vec<ProductView>, String> {
    let id: InstrumentId = product
        .code
        .trim()
        .parse()
        .map_err(|e| format!("品种代码非法 {}: {e}", product.code))?;
    if !id.is_continuous() {
        return Err(format!(
            "{} 是具体合约，品种代码只写字母部分（如 rb、MA）",
            id
        ));
    }
    if product.tick_size <= 0.0 {
        return Err("最小变动价位必须大于 0".into());
    }
    if product.multiplier <= 0 {
        return Err("合约乘数必须大于 0".into());
    }
    if !(0.0..=1.0).contains(&product.margin_rate) {
        return Err("保证金率应在 0~1 之间（0.12 表示 12%）".into());
    }
    if !(0.0..=1.0).contains(&product.price_limit_pct) {
        return Err("涨跌停板比例应在 0~1 之间（0.07 表示 7%）".into());
    }
    check_rate("开仓", &product.commission_open)?;
    check_rate("平仓", &product.commission_close)?;
    if let Some(rate) = &product.commission_close_today {
        check_rate("平今", rate)?;
    }

    let mut session = Vec::new();
    for text in &product.session {
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        session.push(
            text.parse::<Session>()
                .map_err(|e| format!("交易时段 {text} 非法（应形如 09:00-10:15）: {e}"))?,
        );
    }

    let spec = InstrumentSpec {
        id: id.clone(),
        name: product.name.trim().to_string(),
        tick_size: product.tick_size,
        multiplier: product.multiplier,
        margin_rate: product.margin_rate,
        commission_open: product.commission_open,
        commission_close: product.commission_close,
        commission_close_today: product.commission_close_today,
        session,
        price_limit_pct: product.price_limit_pct,
        option: None,
    };
    InstrumentSpecs::save_product(state.paths.config_file("instruments.toml"), &spec)
        .map_err(err)?;

    let info_path = state.paths.config_file("products.toml");
    let mut infos = ProductInfos::load_or_default(&info_path).map_err(err)?;
    infos.insert(ProductInfo {
        code: id.product(),
        category: product.category.trim().to_string(),
        quote_unit: product.quote_unit.trim().to_string(),
        contract_months: product.contract_months.trim().to_string(),
        last_trading_day: product.last_trading_day.trim().to_string(),
        delivery: product.delivery.trim().to_string(),
        description: product.description.trim().to_string(),
    });
    infos.save(&info_path).map_err(err)?;

    state.reload_specs()?;
    products_of(&state)
}
