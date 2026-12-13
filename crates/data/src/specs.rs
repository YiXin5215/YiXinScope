//! 合约规格表：静态 TOML + 内置兜底。
//!
//! 回测使用「品种」规格（如 `rb`），实盘契约按 `rb2601` 查询时
//! 先精确匹配，再退回品种级规格。

use std::collections::HashMap;
use std::path::Path;

use yixin_core::{CommissionRate, InstrumentId, InstrumentSpec, OptionSpec, Session, SpecSource};

use crate::error::{DataError, Result};

/// CTP 合约表里的一行，期货与期权共用。
#[derive(Debug, Clone)]
pub struct ContractRow {
    pub id: InstrumentId,
    pub tick_size: f64,
    pub multiplier: i64,
    /// 期权属性；期货为 `None`。
    pub option: Option<OptionSpec>,
}

/// 品种代码 → 中文名。
///
/// `config/instruments.toml` 由 CTP 合约表导入，部分品种不带名称；这里按品种
/// 兜底补全，保证行情页、自选列表和品种页显示中文名。
const PRODUCT_NAMES: &[(&str, &str)] = &[
    // 中金所
    ("IF", "沪深300"),
    ("IC", "中证500"),
    ("IH", "上证50"),
    ("IM", "中证1000"),
    ("T", "十年国债"),
    ("TF", "五年国债"),
    ("TL", "三十年国债"),
    ("TS", "二年国债"),
    // 上期所
    ("rb", "螺纹钢"),
    ("hc", "热卷"),
    ("cu", "沪铜"),
    ("al", "沪铝"),
    ("zn", "沪锌"),
    ("pb", "铅"),
    ("ni", "沪镍"),
    ("sn", "锡"),
    ("au", "沪金"),
    ("ag", "沪银"),
    ("ru", "天然橡胶"),
    ("bu", "沥青"),
    ("fu", "燃料油"),
    ("sp", "纸浆"),
    ("ss", "不锈钢"),
    ("ao", "氧化铝"),
    ("br", "丁二烯橡胶"),
    ("ad", "铸造铝合金"),
    ("op", "胶版印刷纸"),
    ("wr", "线材"),
    // 能源中心
    ("sc", "原油"),
    ("lu", "低硫燃料油"),
    ("nr", "20号胶"),
    ("bc", "国际铜"),
    ("ec", "集运指数(欧线)"),
    // 大商所
    ("a", "豆一"),
    ("b", "豆二"),
    ("m", "豆粕"),
    ("y", "豆油"),
    ("p", "棕榈油"),
    ("c", "玉米"),
    ("cs", "淀粉"),
    ("i", "铁矿石"),
    ("j", "焦炭"),
    ("jm", "焦煤"),
    ("jd", "鸡蛋"),
    ("l", "塑料"),
    ("v", "PVC"),
    ("pp", "聚丙烯"),
    ("eg", "乙二醇"),
    ("eb", "苯乙烯"),
    ("pg", "液化石油气"),
    ("lh", "生猪"),
    ("rr", "粳米"),
    ("lg", "原木"),
    ("bz", "纯苯"),
    ("bb", "胶合板"),
    ("fb", "纤维板"),
    // 郑商所
    ("SR", "白糖"),
    ("CF", "棉花"),
    ("CY", "棉纱"),
    ("TA", "PTA"),
    ("MA", "甲醇"),
    ("FG", "玻璃"),
    ("SA", "纯碱"),
    ("UR", "尿素"),
    ("PF", "短纤"),
    ("PX", "对二甲苯"),
    ("SH", "烧碱"),
    ("PR", "瓶片"),
    ("PL", "丙烯"),
    ("OI", "菜油"),
    ("RM", "菜粕"),
    ("RS", "菜籽"),
    ("AP", "苹果"),
    ("CJ", "红枣"),
    ("PK", "花生"),
    ("SO", "葵花籽油"),
    ("SF", "硅铁"),
    ("SM", "锰硅"),
    ("ZC", "动力煤"),
    ("JR", "粳稻"),
    ("RI", "早籼稻"),
    ("WH", "强麦"),
    ("PM", "普麦"),
    // 广期所
    ("si", "工业硅"),
    ("lc", "碳酸锂"),
    ("ps", "多晶硅"),
    ("li", "氢氧化锂"),
    ("pd", "钯"),
    ("pt", "铂"),
];

/// 按品种代码查中文名（品种代码在各交易所内大小写不一致）。
fn product_chinese_name(product: &str) -> Option<&'static str> {
    PRODUCT_NAMES
        .iter()
        .find(|(code, _)| code.eq_ignore_ascii_case(product))
        .map(|(_, name)| *name)
}

/// 补全规范展示名：期货按品种补中文名，期权名里带裸合约代码的替换成品中文名。
fn fill_display_name(spec: &mut InstrumentSpec) {
    let Some(product_name) = product_chinese_name(&spec.id.product()) else {
        return;
    };
    if let Some(opt) = spec.id.option_code() {
        if spec.name.trim().is_empty() || spec.name.contains(&opt.underlying.to_string()) {
            let label = match opt.option_type {
                yixin_core::OptionType::Call => "看涨",
                yixin_core::OptionType::Put => "看跌",
            };
            spec.name = format!("{product_name}{label}{}", fmt_strike(opt.strike_price));
        }
        return;
    }
    if spec.name.trim().is_empty() {
        spec.name = product_name.to_string();
    }
}

#[derive(Debug, Clone, Default)]
pub struct InstrumentSpecs {
    by_id: HashMap<InstrumentId, InstrumentSpec>,
    by_product: HashMap<String, InstrumentSpec>,
    /// 品种级条目（代码不含月份），供品种列表与配置回写使用。
    product_specs: HashMap<String, InstrumentSpec>,
}

#[derive(serde::Deserialize)]
struct SpecFile {
    #[serde(default)]
    instrument: Vec<InstrumentSpec>,
}

impl InstrumentSpecs {
    pub fn new() -> Self {
        Self::from_specs(builtin_specs())
    }

    pub fn from_specs(specs: Vec<InstrumentSpec>) -> Self {
        let mut s = InstrumentSpecs::default();
        for spec in specs {
            s.insert(spec);
        }
        s
    }

    /// 从 TOML 载入；文件不存在时使用内置表。
    pub fn load_or_builtin(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if !path.exists() {
            return Ok(Self::new());
        }
        let text = std::fs::read_to_string(path)?;
        let file: SpecFile = toml::from_str(&text).map_err(|e| DataError::Toml {
            path: path.display().to_string(),
            source: e,
        })?;
        let mut specs = Self::new();
        for spec in file.instrument {
            specs.insert(spec);
        }
        Ok(specs)
    }

    pub fn insert(&mut self, mut spec: InstrumentSpec) {
        fill_display_name(&mut spec);
        // 期权不能写进品种表：否则期权规格会覆盖同品种的期货规格，
        // 且按品种回退查询会把期货规格误当成期权规格。
        if spec.option.is_some() || spec.id.is_option() {
            self.by_id.insert(spec.id.clone(), spec);
            return;
        }
        self.by_product.insert(spec.id.product(), spec.clone());
        if spec.id.is_continuous() {
            self.product_specs.insert(spec.id.product(), spec.clone());
        }
        self.by_id.insert(spec.id.clone(), spec);
    }

    /// 精确合约 → 品种规格；期权只做精确匹配，不回退到品种。
    pub fn get(&self, id: &InstrumentId) -> Option<&InstrumentSpec> {
        if let Some(spec) = self.by_id.get(id) {
            return Some(spec);
        }
        if id.is_option() {
            return None;
        }
        self.by_product.get(&id.product())
    }

    /// 取 tick_size，未知合约按 1.0 兜底（仅影响展示精度，不用于成交判断）。
    pub fn tick_size(&self, id: &InstrumentId) -> f64 {
        self.get(id).map(|s| s.tick_size).unwrap_or(1.0)
    }

    pub fn len(&self) -> usize {
        self.by_id.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_id.is_empty()
    }

    /// 品种级规格（不含具体合约），按代码排序。
    ///
    /// 品种表里还没配置的品种（多见于 CTP 合约表导入），用该品种的一份合约合成
    /// 品种级条目，保证品种列表和行情页都能取到中文名。
    pub fn all(&self) -> Vec<InstrumentSpec> {
        let mut entries = self.product_specs.clone();
        for (product, spec) in &self.by_product {
            if entries.contains_key(product) {
                continue;
            }
            let mut product_spec = spec.clone();
            product_spec.id = InstrumentId::new(spec.id.exchange(), product.clone());
            product_spec.option = None;
            if let Some(name) = product_chinese_name(product) {
                product_spec.name = name.to_string();
            }
            entries.insert(product.clone(), product_spec);
        }
        let mut v: Vec<InstrumentSpec> = entries.into_values().collect();
        v.sort_by(|a, b| a.id.to_string().cmp(&b.id.to_string()));
        v
    }

    /// 已导入的期权合约，按代码排序。
    pub fn options(&self) -> Vec<InstrumentSpec> {
        let mut v: Vec<InstrumentSpec> = self
            .by_id
            .values()
            .filter(|s| s.is_option())
            .cloned()
            .collect();
        v.sort_by(|a, b| a.id.to_string().cmp(&b.id.to_string()));
        v
    }

    /// 指定标的期货下的期权合约。
    pub fn options_of(&self, underlying: &InstrumentId) -> Vec<InstrumentSpec> {
        let mut v: Vec<InstrumentSpec> = self
            .by_id
            .values()
            .filter(|s| {
                s.option
                    .as_ref()
                    .is_some_and(|o| &o.underlying == underlying)
            })
            .cloned()
            .collect();
        v.sort_by(|a, b| a.id.to_string().cmp(&b.id.to_string()));
        v
    }

    /// 保存品种规格：写入品种级条目，同时把费率/保证金/时段同步到该品种的
    /// 具体合约；具体合约的 `tick_size` / `multiplier` 由交易所给出，保持原值。
    pub fn save_product(path: impl AsRef<Path>, spec: &InstrumentSpec) -> Result<()> {
        let path = path.as_ref();
        let mut entries = Self::read_file(path)?;
        let product = spec.id.product();
        let mut found = false;
        for entry in entries.iter_mut() {
            if entry.id.product() != product {
                continue;
            }
            if entry.id.is_continuous() {
                *entry = spec.clone();
                found = true;
                continue;
            }
            // 期权名称包含行权价，不能被品种名覆盖。
            if !entry.id.is_option() {
                entry.name = spec.name.clone();
            }
            entry.margin_rate = spec.margin_rate;
            entry.commission_open = spec.commission_open.clone();
            entry.commission_close = spec.commission_close.clone();
            entry.commission_close_today = spec.commission_close_today.clone();
            entry.session = spec.session.clone();
            entry.price_limit_pct = spec.price_limit_pct;
        }
        if !found {
            entries.push(spec.clone());
        }
        Self::write_file(path, &entries)
    }

    fn read_file(path: &Path) -> Result<Vec<InstrumentSpec>> {
        if !path.exists() {
            return Ok(Vec::new());
        }
        let text = std::fs::read_to_string(path)?;
        let file: SpecFile = toml::from_str(&text).map_err(|e| DataError::Toml {
            path: path.display().to_string(),
            source: e,
        })?;
        Ok(file.instrument)
    }

    fn write_file(path: &Path, entries: &[InstrumentSpec]) -> Result<()> {
        #[derive(serde::Serialize)]
        struct SpecFileOut<'a> {
            instrument: Vec<&'a InstrumentSpec>,
        }
        let text = toml::to_string_pretty(&SpecFileOut {
            instrument: entries.iter().collect(),
        })
        .map_err(|e| DataError::Schema(format!("合约表序列化失败: {e}")))?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, text)?;
        Ok(())
    }

    /// 用 CTP 合约表重建 `instruments.toml`：品种级条目保持原样，
    /// 具体合约（含期权）条目由 `contracts` 生成，费率/时段等字段
    /// 沿用标的期货所属品种的规格。
    ///
    /// 返回写入的具体合约条数。
    pub fn save_contracts(path: impl AsRef<Path>, contracts: &[ContractRow]) -> Result<usize> {
        let path = path.as_ref();
        // 现有文件可能含有旧版本写入的非法合约代码，解析失败时退回内置表重建。
        let specs = Self::load_or_builtin(path).unwrap_or_else(|_| Self::new());
        let mut out: Vec<InstrumentSpec> = specs.product_specs.values().cloned().collect();
        let mut written = 0usize;
        for row in contracts {
            if row.tick_size <= 0.0 || row.multiplier <= 0 {
                continue;
            }
            // 期权代码必须能被重新解析（品种前缀可推断交易所），否则写进
            // instruments.toml 后下次启动会整体加载失败。
            if row.option.is_some()
                && (!row.id.is_option() || row.id.to_string().parse::<InstrumentId>().is_err())
            {
                continue;
            }
            // 期权继承标的品种的费率/时段；期货沿用自身规格。
            let base = match &row.option {
                Some(opt) => specs.by_product.get(&opt.underlying.product()).cloned(),
                None => specs.get(&row.id).cloned(),
            };
            let mut spec = base.unwrap_or_else(|| default_spec(row));
            spec.id = row.id.clone();
            spec.tick_size = row.tick_size;
            spec.multiplier = row.multiplier;
            if let Some(opt) = &row.option {
                let label = match opt.option_type {
                    yixin_core::OptionType::Call => "看涨",
                    yixin_core::OptionType::Put => "看跌",
                };
                let base_name = if spec.name.is_empty() {
                    opt.underlying.to_string()
                } else {
                    spec.name.clone()
                };
                spec.name = format!("{base_name}{label}{}", fmt_strike(opt.strike_price));
                spec.option = Some(opt.clone());
            } else {
                spec.option = None;
            }
            out.push(spec);
            written += 1;
        }
        out.sort_by(|a, b| a.id.to_string().cmp(&b.id.to_string()));
        out.dedup_by(|a, b| a.id == b.id);
        Self::write_file(path, &out)?;
        Ok(written)
    }
}

impl SpecSource for InstrumentSpecs {
    fn spec(&self, id: &InstrumentId) -> Option<InstrumentSpec> {
        self.get(id).cloned()
    }

    fn tick_size(&self, id: &InstrumentId) -> f64 {
        self.get(id).map(|s| s.tick_size).unwrap_or(1.0)
    }
}

fn parse_sessions(v: &[&str]) -> Vec<Session> {
    v.iter().filter_map(|s| s.parse().ok()).collect()
}

fn default_spec(row: &ContractRow) -> InstrumentSpec {
    InstrumentSpec {
        id: row.id.clone(),
        name: String::new(),
        tick_size: row.tick_size,
        multiplier: row.multiplier,
        margin_rate: 0.12,
        commission_open: CommissionRate::Ratio(0.0001),
        commission_close: CommissionRate::Ratio(0.0001),
        commission_close_today: None,
        session: Vec::new(),
        price_limit_pct: 0.07,
        option: row.option.clone(),
    }
}

fn fmt_strike(v: f64) -> String {
    if (v.fract()).abs() < 1e-9 {
        format!("{v:.0}")
    } else {
        format!("{v}")
    }
}

macro_rules! spec {
    ($ex:literal, $sym:literal, $name:literal, $tick:expr, $mult:expr, $margin:expr, $open:expr, $close:expr, $close_today:expr, $sessions:expr) => {{
        let id: InstrumentId = concat!($ex, ".", $sym)
            .parse()
            .expect("内置合约代码必须合法");
        let close_today = match $close_today {
            Some(v) => Some(CommissionRate::Ratio(v)),
            None => None,
        };
        InstrumentSpec {
            id,
            name: $name.to_string(),
            tick_size: $tick,
            multiplier: $mult,
            margin_rate: $margin,
            commission_open: CommissionRate::Ratio($open),
            commission_close: CommissionRate::Ratio($close),
            commission_close_today: close_today,
            session: parse_sessions($sessions),
            price_limit_pct: 0.07,
            option: None,
        }
    }};
}

#[allow(clippy::too_many_arguments)]
fn per_lot_spec(
    ex: &str,
    sym: &str,
    name: &str,
    tick: f64,
    mult: i64,
    margin: f64,
    open: f64,
    close: f64,
    day_only: bool,
) -> InstrumentSpec {
    let id: InstrumentId = format!("{ex}.{sym}").parse().expect("内置合约代码必须合法");
    let mut spec = InstrumentSpec {
        id,
        name: name.to_string(),
        tick_size: tick,
        multiplier: mult,
        margin_rate: margin,
        commission_open: CommissionRate::PerLot { per_lot: open },
        commission_close: CommissionRate::PerLot { per_lot: close },
        commission_close_today: None,
        session: Vec::new(),
        price_limit_pct: 0.07,
        option: None,
    };
    spec.session = if day_only {
        parse_sessions(DAY_SESSIONS)
    } else {
        parse_sessions(NIGHT_DAY_SESSIONS)
    };
    spec
}

const DAY_SESSIONS: &[&str] = &["09:00-10:15", "10:30-11:30", "13:30-15:00"];
const NIGHT_DAY_SESSIONS: &[&str] = &["21:00-23:00", "09:00-10:15", "10:30-11:30", "13:30-15:00"];
const NIGHT_LATE_SESSIONS: &[&str] = &["21:00-02:30", "09:00-10:15", "10:30-11:30", "13:30-15:00"];

/// 内置的常用品种规格（演示与回测兜底；生产以 `config/instruments.toml` 为准）。
pub fn builtin_specs() -> Vec<InstrumentSpec> {
    let mut v = vec![
        spec!(
            "SHFE",
            "rb",
            "螺纹钢",
            1.0,
            10,
            0.10,
            0.0001,
            0.0001,
            Some(0.0003),
            NIGHT_DAY_SESSIONS
        ),
        spec!(
            "SHFE",
            "hc",
            "热卷",
            1.0,
            10,
            0.10,
            0.0001,
            0.0001,
            Some(0.0003),
            NIGHT_DAY_SESSIONS
        ),
        spec!(
            "SHFE",
            "cu",
            "沪铜",
            10.0,
            5,
            0.10,
            0.00005,
            0.00005,
            Some(0.0001),
            NIGHT_DAY_SESSIONS
        ),
        spec!(
            "SHFE",
            "al",
            "沪铝",
            5.0,
            5,
            0.10,
            0.00006,
            0.00006,
            Some(0.0001),
            NIGHT_DAY_SESSIONS
        ),
        spec!(
            "SHFE",
            "au",
            "沪金",
            0.02,
            1000,
            0.10,
            0.0001,
            0.0001,
            Some(0.0002),
            NIGHT_LATE_SESSIONS
        ),
        spec!(
            "SHFE",
            "ag",
            "沪银",
            1.0,
            15,
            0.12,
            0.00005,
            0.00005,
            Some(0.0001),
            NIGHT_LATE_SESSIONS
        ),
        spec!(
            "DCE",
            "i",
            "铁矿石",
            0.5,
            100,
            0.12,
            0.0001,
            0.0001,
            None,
            NIGHT_DAY_SESSIONS
        ),
        spec!(
            "DCE",
            "j",
            "焦炭",
            0.5,
            100,
            0.15,
            0.0001,
            0.0001,
            None,
            NIGHT_DAY_SESSIONS
        ),
        spec!(
            "DCE",
            "m",
            "豆粕",
            1.0,
            10,
            0.09,
            0.00005,
            0.00005,
            None,
            NIGHT_DAY_SESSIONS
        ),
        spec!(
            "DCE",
            "y",
            "豆油",
            2.0,
            10,
            0.09,
            0.00005,
            0.00005,
            None,
            NIGHT_DAY_SESSIONS
        ),
        spec!(
            "DCE",
            "p",
            "棕榈油",
            2.0,
            10,
            0.10,
            0.00005,
            0.00005,
            None,
            NIGHT_DAY_SESSIONS
        ),
        spec!(
            "DCE",
            "pp",
            "聚丙烯",
            1.0,
            5,
            0.09,
            0.00005,
            0.00005,
            None,
            NIGHT_DAY_SESSIONS
        ),
        spec!(
            "DCE",
            "l",
            "塑料",
            1.0,
            5,
            0.09,
            0.00005,
            0.00005,
            None,
            NIGHT_DAY_SESSIONS
        ),
        spec!(
            "DCE",
            "v",
            "PVC",
            1.0,
            5,
            0.09,
            0.00005,
            0.00005,
            None,
            NIGHT_DAY_SESSIONS
        ),
        spec!(
            "DCE",
            "eg",
            "乙二醇",
            1.0,
            10,
            0.10,
            0.0001,
            0.0001,
            None,
            NIGHT_DAY_SESSIONS
        ),
        spec!(
            "CZCE",
            "TA",
            "PTA",
            2.0,
            5,
            0.09,
            0.00005,
            0.00005,
            None,
            NIGHT_DAY_SESSIONS
        ),
        spec!(
            "CZCE",
            "MA",
            "甲醇",
            1.0,
            10,
            0.10,
            0.00005,
            0.00005,
            None,
            NIGHT_DAY_SESSIONS
        ),
        spec!(
            "CZCE",
            "SR",
            "白糖",
            1.0,
            10,
            0.09,
            0.00005,
            0.00005,
            None,
            NIGHT_DAY_SESSIONS
        ),
        spec!(
            "CZCE",
            "CF",
            "棉花",
            5.0,
            5,
            0.09,
            0.00005,
            0.00005,
            None,
            NIGHT_DAY_SESSIONS
        ),
        spec!(
            "CZCE",
            "FG",
            "玻璃",
            1.0,
            20,
            0.12,
            0.0001,
            0.0001,
            None,
            NIGHT_DAY_SESSIONS
        ),
        spec!(
            "CZCE",
            "SA",
            "纯碱",
            1.0,
            20,
            0.12,
            0.0001,
            0.0001,
            None,
            NIGHT_DAY_SESSIONS
        ),
        spec!(
            "CZCE",
            "AP",
            "苹果",
            1.0,
            10,
            0.12,
            0.0001,
            0.0001,
            None,
            DAY_SESSIONS
        ),
        spec!(
            "SHFE",
            "ru",
            "橡胶",
            5.0,
            10,
            0.12,
            0.00005,
            0.00005,
            Some(0.0001),
            NIGHT_DAY_SESSIONS
        ),
        spec!(
            "INE",
            "sc",
            "原油",
            0.1,
            1000,
            0.15,
            0.00005,
            0.00005,
            Some(0.0001),
            NIGHT_LATE_SESSIONS
        ),
        spec!(
            "CFFEX",
            "IF",
            "沪深300",
            0.2,
            300,
            0.12,
            0.000023,
            0.000023,
            Some(0.00023),
            DAY_SESSIONS
        ),
        spec!(
            "CFFEX",
            "IC",
            "中证500",
            0.2,
            200,
            0.14,
            0.000023,
            0.000023,
            Some(0.00023),
            DAY_SESSIONS
        ),
        spec!(
            "CFFEX",
            "IH",
            "上证50",
            0.2,
            300,
            0.12,
            0.000023,
            0.000023,
            Some(0.00023),
            DAY_SESSIONS
        ),
        spec!(
            "CFFEX",
            "IM",
            "中证1000",
            0.2,
            200,
            0.15,
            0.000023,
            0.000023,
            Some(0.00023),
            DAY_SESSIONS
        ),
        spec!(
            "CFFEX",
            "T",
            "十年国债",
            0.005,
            10000,
            0.02,
            3.0 / 1e6,
            3.0 / 1e6,
            None,
            DAY_SESSIONS
        ),
    ];
    v.push(per_lot_spec(
        "SHFE", "ni", "沪镍", 10.0, 1, 0.12, 3.0, 3.0, false,
    ));
    v.push(per_lot_spec(
        "DCE", "jd", "鸡蛋", 1.0, 10, 0.10, 0.00015, 0.00015, false,
    ));
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_has_core_products() {
        let s = InstrumentSpecs::new();
        assert!(s.get(&"SHFE.rb".parse().unwrap()).is_some());
        assert!(s.get(&"CFFEX.IF".parse().unwrap()).is_some());
        assert!(s.len() > 20);
    }

    #[test]
    fn contract_falls_back_to_product_spec() {
        let s = InstrumentSpecs::new();
        let spec = s.get(&"rb2601".parse().unwrap()).unwrap();
        assert_eq!(spec.id.to_string(), "SHFE.rb");
        assert_eq!(spec.tick_size, 1.0);
        assert_eq!(s.tick_size(&"SHFE.xx2601".parse().unwrap()), 1.0);
    }

    #[test]
    fn missing_contract_name_falls_back_to_chinese_product_name() {
        let mut specs = InstrumentSpecs::new();
        let id: InstrumentId = "SHFE.fu2701".parse().unwrap();
        let mut spec = specs.get(&"SHFE.rb".parse().unwrap()).unwrap().clone();
        spec.id = id.clone();
        spec.name = String::new();
        specs.insert(spec);

        assert_eq!(specs.get(&id).unwrap().name, "燃料油");
        // 品种列表里也能按品种取到中文名（自选列表按品种回退展示）。
        let product = "SHFE.fu".parse().unwrap();
        assert_eq!(specs.get(&product).unwrap().name, "燃料油");
        assert!(
            specs
                .all()
                .iter()
                .any(|s| s.id == product && s.name == "燃料油")
        );
    }

    #[test]
    fn legacy_option_name_uses_chinese_product_name() {
        let mut specs = InstrumentSpecs::new();
        let id: InstrumentId = "CZCE.SO705C10000".parse().unwrap();
        let mut spec = specs.get(&"SHFE.rb".parse().unwrap()).unwrap().clone();
        spec.id = id.clone();
        spec.name = "CZCE.SO705看涨10000".to_string();
        spec.option = Some(OptionSpec {
            option_type: yixin_core::OptionType::Call,
            strike_price: 10000.0,
            underlying: "CZCE.SO705".parse().unwrap(),
            expiry_date: None,
            sell_margin_rate: None,
        });
        specs.insert(spec);

        assert_eq!(specs.get(&id).unwrap().name, "葵花籽油看涨10000");
    }

    #[test]
    fn close_today_differs_for_shfe() {
        let s = InstrumentSpecs::new();
        let spec = s.get(&"SHFE.rb".parse().unwrap()).unwrap();
        assert!(spec.commission_close_today.is_some());
        let dce = s.get(&"DCE.m".parse().unwrap()).unwrap();
        assert!(dce.commission_close_today.is_none());
    }

    #[test]
    fn all_returns_sorted_product_level_specs() {
        let mut specs = InstrumentSpecs::new();
        specs.insert(spec!(
            "SHFE",
            "rb2601",
            "螺纹钢",
            1.0,
            10,
            0.10,
            0.0001,
            0.0001,
            None,
            NIGHT_DAY_SESSIONS
        ));
        let all = specs.all();
        assert!(all.iter().all(|s| s.id.is_continuous()));
        assert!(
            all.windows(2)
                .all(|w| w[0].id.to_string() <= w[1].id.to_string())
        );
    }

    #[test]
    fn save_product_syncs_contract_fields() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("instruments.toml");
        let product = spec!(
            "SHFE",
            "rb",
            "螺纹钢",
            1.0,
            10,
            0.10,
            0.0001,
            0.0001,
            Some(0.0003),
            NIGHT_DAY_SESSIONS
        );
        let contract = spec!(
            "SHFE",
            "rb2601",
            "螺纹钢",
            1.0,
            10,
            0.10,
            0.0001,
            0.0001,
            Some(0.0003),
            NIGHT_DAY_SESSIONS
        );
        InstrumentSpecs::write_file(&path, &[product.clone(), contract]).unwrap();

        let mut updated = product;
        updated.margin_rate = 0.14;
        updated.commission_open = CommissionRate::PerLot { per_lot: 5.0 };
        InstrumentSpecs::save_product(&path, &updated).unwrap();

        let reloaded = InstrumentSpecs::load_or_builtin(&path).unwrap();
        let rb = reloaded.get(&"rb".parse().unwrap()).unwrap();
        assert_eq!(rb.margin_rate, 0.14);
        assert_eq!(rb.commission_open, CommissionRate::PerLot { per_lot: 5.0 });
        // 具体合约同步费率与保证金，但 tick/乘数保持原值。
        let c = reloaded.get(&"rb2601".parse().unwrap()).unwrap();
        assert_eq!(c.margin_rate, 0.14);
        assert_eq!(c.tick_size, 1.0);
        assert_eq!(c.multiplier, 10);
    }

    #[test]
    fn option_spec_stays_out_of_product_table() {
        let mut specs = InstrumentSpecs::new();
        let id: InstrumentId = "rb2612C2750".parse().unwrap();
        let mut spec = specs.get(&"SHFE.rb".parse().unwrap()).unwrap().clone();
        spec.id = id.clone();
        spec.option = Some(OptionSpec {
            option_type: yixin_core::OptionType::Call,
            strike_price: 2750.0,
            underlying: "rb2612".parse().unwrap(),
            expiry_date: chrono::NaiveDate::from_ymd_opt(2026, 12, 5),
            sell_margin_rate: None,
        });
        specs.insert(spec);

        assert_eq!(specs.options().len(), 1);
        assert!(specs.get(&id).unwrap().is_option());
        // 期权不会覆盖品种/期货规格，也不参与品种列表。
        assert_eq!(specs.all().len(), InstrumentSpecs::new().all().len());
        assert!(!specs.get(&"rb2601".parse().unwrap()).unwrap().is_option());
        // 无法识别的期权代码不做品种回退。
        assert!(specs.get(&"rb2701C3000".parse().unwrap()).is_none());
    }

    #[test]
    fn save_contracts_imports_options_with_underlying_fees() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("instruments.toml");
        let option_id: InstrumentId = "rb2612C2750".parse().unwrap();
        let rows = vec![
            ContractRow {
                id: "rb2601".parse().unwrap(),
                tick_size: 1.0,
                multiplier: 10,
                option: None,
            },
            ContractRow {
                id: option_id.clone(),
                tick_size: 0.2,
                multiplier: 10,
                option: Some(OptionSpec {
                    option_type: yixin_core::OptionType::Call,
                    strike_price: 2750.0,
                    underlying: "rb2612".parse().unwrap(),
                    expiry_date: chrono::NaiveDate::from_ymd_opt(2026, 12, 5),
                    sell_margin_rate: None,
                }),
            },
        ];
        assert_eq!(InstrumentSpecs::save_contracts(&path, &rows).unwrap(), 2);

        let specs = InstrumentSpecs::load_or_builtin(&path).unwrap();
        let futures = specs.get(&"SHFE.rb".parse().unwrap()).unwrap();
        let opt = specs.get(&option_id).unwrap();
        assert!(opt.is_option());
        assert_eq!(opt.option.as_ref().unwrap().strike_price, 2750.0);
        assert_eq!(opt.tick_size, 0.2);
        // 期权继承标的品种的保证金率与手续费。
        assert_eq!(opt.margin_rate, futures.margin_rate);
        assert_eq!(opt.commission_open, futures.commission_open);
        assert_eq!(specs.options_of(&"rb2612".parse().unwrap()).len(), 1);
    }
}
