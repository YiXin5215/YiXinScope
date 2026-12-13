//! 合约唯一标识：统一使用「交易所.合约」写法，如 `SHFE.rb2601`、`CZCE.MA605`。
//!
//! - 规范形式始终带交易所前缀，`Display`、序列化、数据目录与界面都用它；
//! - 解析时仍兼容 CTP 原生代码（`rb2601`），交易所由品种前缀推断；
//! - 郑商所/中金所代码大写（郑商所 4 位年份归并为 3 位），其余交易所小写；
//! - 交易所与合约代码分开保留，供 CTP 下单/订阅等边界转换使用。

use std::fmt;
use std::str::FromStr;
use std::sync::Arc;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::error::{CoreError, Result};

/// 品种前缀 → 交易所（大小写不敏感）。
const EXCHANGE_BY_PREFIX: &[(&str, &str)] = &[
    // 上期所
    ("rb", "SHFE"),
    ("hc", "SHFE"),
    ("ru", "SHFE"),
    ("bu", "SHFE"),
    ("au", "SHFE"),
    ("ag", "SHFE"),
    ("cu", "SHFE"),
    ("al", "SHFE"),
    ("zn", "SHFE"),
    ("ni", "SHFE"),
    ("sn", "SHFE"),
    ("pb", "SHFE"),
    ("sp", "SHFE"),
    ("ss", "SHFE"),
    ("ao", "SHFE"),
    ("br", "SHFE"),
    ("fu", "SHFE"),
    // 大商所
    ("i", "DCE"),
    ("j", "DCE"),
    ("jm", "DCE"),
    ("jd", "DCE"),
    ("eg", "DCE"),
    ("pp", "DCE"),
    ("l", "DCE"),
    ("v", "DCE"),
    ("p", "DCE"),
    ("y", "DCE"),
    ("a", "DCE"),
    ("b", "DCE"),
    ("c", "DCE"),
    ("cs", "DCE"),
    ("m", "DCE"),
    ("eb", "DCE"),
    ("pg", "DCE"),
    ("lh", "DCE"),
    ("bb", "DCE"),
    ("fb", "DCE"),
    ("rr", "DCE"),
    ("lg", "DCE"),
    ("bz", "DCE"),
    // 郑商所（代码大写）
    ("MA", "CZCE"),
    ("CF", "CZCE"),
    ("SR", "CZCE"),
    ("TA", "CZCE"),
    ("FG", "CZCE"),
    ("SA", "CZCE"),
    ("ZC", "CZCE"),
    ("UR", "CZCE"),
    ("OI", "CZCE"),
    ("RM", "CZCE"),
    ("AP", "CZCE"),
    ("PK", "CZCE"),
    ("SM", "CZCE"),
    ("SF", "CZCE"),
    ("PF", "CZCE"),
    ("CY", "CZCE"),
    ("CJ", "CZCE"),
    ("JR", "CZCE"),
    ("RI", "CZCE"),
    ("LR", "CZCE"),
    ("RS", "CZCE"),
    ("PM", "CZCE"),
    ("WH", "CZCE"),
    ("SH", "CZCE"),
    ("PX", "CZCE"),
    ("PR", "CZCE"),
    ("PL", "CZCE"),
    // 中金所
    ("IF", "CFFEX"),
    ("IC", "CFFEX"),
    ("IH", "CFFEX"),
    ("IM", "CFFEX"),
    ("T", "CFFEX"),
    ("TF", "CFFEX"),
    ("TS", "CFFEX"),
    // 广期所
    ("si", "GFEX"),
    ("lc", "GFEX"),
    ("ps", "GFEX"),
    // 能源中心
    ("sc", "INE"),
    ("lu", "INE"),
    ("nr", "INE"),
    ("bc", "INE"),
    ("ec", "INE"),
];

/// 已知交易所；未知交易所不套用大小写规则。
const EXCHANGES: &[&str] = &["SHFE", "DCE", "CZCE", "CFFEX", "GFEX", "INE"];

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct InstrumentId {
    exchange: Arc<str>,
    symbol: Arc<str>,
}

impl InstrumentId {
    pub fn new(exchange: impl Into<Arc<str>>, symbol: impl Into<Arc<str>>) -> Self {
        let exchange: Arc<str> = exchange.into();
        let exchange: Arc<str> = Arc::from(exchange.trim().to_ascii_uppercase());
        let symbol: Arc<str> = symbol.into();
        let symbol = normalize_code(&exchange, &symbol);
        InstrumentId {
            exchange,
            symbol: Arc::from(symbol),
        }
    }

    /// 解析合约标识：规范写法 `SHFE.rb2601`，兼容 CTP 原生代码 `rb2601`。
    pub fn parse(s: &str) -> Result<Self> {
        s.parse()
    }

    #[inline]
    pub fn exchange(&self) -> &str {
        &self.exchange
    }

    #[inline]
    pub fn symbol(&self) -> &str {
        &self.symbol
    }

    /// 品种代码（去掉月份），如 `rb2601` → `rb`、`MA605` → `MA`。
    pub fn product(&self) -> String {
        self.symbol
            .chars()
            .take_while(|c| c.is_ascii_alphabetic())
            .collect()
    }

    /// 是否为主力连续序列（品种代码不带数字，如 `rb`）。
    pub fn is_continuous(&self) -> bool {
        !self.symbol.chars().any(|c| c.is_ascii_digit())
    }

    /// 是否中金所合约。
    pub fn is_cffex(&self) -> bool {
        self.exchange.eq_ignore_ascii_case("CFFEX")
    }

    /// 交易所是否支持 CTP 原生市价单（AnyPrice）。
    ///
    /// 目前仅中金所支持；其余交易所直接发市价会被以「不支持的报单类型」拒单，
    /// 调用方应先转换为带保护的限价单。
    pub fn supports_market_order(&self) -> bool {
        self.is_cffex()
    }

    /// 平仓是否需要区分今仓/昨仓（上期所、能源中心）。
    pub fn splits_close_offsets(&self) -> bool {
        matches!(self.exchange.as_ref(), "SHFE" | "INE")
    }
}

impl fmt::Display for InstrumentId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.exchange, self.symbol)
    }
}

impl FromStr for InstrumentId {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self> {
        let raw = s.trim();
        if raw.is_empty() {
            return Err(CoreError::InvalidInstrument(s.to_string()));
        }
        if let Some((exchange, symbol)) = raw.split_once('.') {
            let (exchange, symbol) = (exchange.trim(), symbol.trim());
            if exchange.is_empty() || symbol.is_empty() {
                return Err(CoreError::InvalidInstrument(s.to_string()));
            }
            return Ok(InstrumentId::new(exchange, symbol));
        }
        let exchange =
            infer_exchange(raw).ok_or_else(|| CoreError::InvalidInstrument(s.to_string()))?;
        Ok(InstrumentId::new(exchange, raw))
    }
}

impl Serialize for InstrumentId {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for InstrumentId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

/// 从品种前缀推断交易所。
fn infer_exchange(code: &str) -> Option<&'static str> {
    let prefix = alpha_prefix(code);
    if prefix.is_empty() {
        return None;
    }
    EXCHANGE_BY_PREFIX
        .iter()
        .find(|(p, _)| p.eq_ignore_ascii_case(prefix))
        .map(|(_, exchange)| *exchange)
}

/// 按交易所规则统一大小写与月份位数。
fn normalize_code(exchange: &str, symbol: &str) -> String {
    let symbol = symbol.trim();
    let prefix = alpha_prefix(symbol);
    if prefix.is_empty() {
        return symbol.to_string();
    }
    let mut name = prefix.to_ascii_uppercase();
    let mut digits = &symbol[prefix.len()..];
    match exchange {
        // 郑商所/中金所大写；郑商所 4 位年份归并为 3 位（MA2605 → MA605）。
        "CZCE" | "CFFEX" => {
            if exchange == "CZCE" && digits.len() == 4 {
                digits = &digits[digits.len() - 3..];
            }
        }
        ex if EXCHANGES.contains(&ex) => name = name.to_ascii_lowercase(),
        _ => name = prefix.to_string(),
    }
    format!("{name}{digits}")
}

fn alpha_prefix(code: &str) -> &str {
    let end = code
        .char_indices()
        .find(|(_, c)| !c.is_ascii_alphabetic())
        .map(|(i, _)| i)
        .unwrap_or(code.len());
    &code[..end]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_display() {
        let id: InstrumentId = "rb2601".parse().unwrap();
        assert_eq!(id.exchange(), "SHFE");
        assert_eq!(id.symbol(), "rb2601");
        assert_eq!(id.to_string(), "SHFE.rb2601");

        // 带前缀写法与原生代码是同一个标识，输出统一为「交易所.合约」。
        let prefixed: InstrumentId = "SHFE.rb2601".parse().unwrap();
        assert_eq!(prefixed, id);
        assert_eq!(prefixed.to_string(), "SHFE.rb2601");
    }

    #[test]
    fn case_and_month_are_normalized() {
        let rb: InstrumentId = "RB2601".parse().unwrap();
        assert_eq!(rb.to_string(), "SHFE.rb2601");
        let ma: InstrumentId = "ma2605".parse().unwrap();
        assert_eq!(ma.exchange(), "CZCE");
        assert_eq!(ma.to_string(), "CZCE.MA605");
        let if_: InstrumentId = "if2611".parse().unwrap();
        assert_eq!(if_.to_string(), "CFFEX.IF2611");
    }

    #[test]
    fn invalid_is_rejected() {
        assert!("".parse::<InstrumentId>().is_err());
        assert!("xx2601".parse::<InstrumentId>().is_err());
        assert!("SHFE.".parse::<InstrumentId>().is_err());
        assert!(".rb2601".parse::<InstrumentId>().is_err());
    }

    #[test]
    fn product_and_continuous() {
        let id = InstrumentId::parse("rb2601").unwrap();
        assert_eq!(id.product(), "rb");
        assert!(!id.is_continuous());
        let c = InstrumentId::parse("rb").unwrap();
        assert!(c.is_continuous());
        assert_eq!(c.exchange(), "SHFE");
    }

    #[test]
    fn explicit_exchange_allows_unknown_prefix() {
        let id: InstrumentId = "SHFE.xx2601".parse().unwrap();
        assert_eq!(id.exchange(), "SHFE");
        assert_eq!(id.to_string(), "SHFE.xx2601");
    }

    #[test]
    fn exchange_trading_rules() {
        let if_: InstrumentId = "IF2611".parse().unwrap();
        assert!(if_.is_cffex());
        assert!(if_.supports_market_order());
        assert!(!if_.splits_close_offsets());

        let rb: InstrumentId = "rb2601".parse().unwrap();
        assert!(!rb.is_cffex());
        assert!(!rb.supports_market_order());
        assert!(rb.splits_close_offsets());

        let sc: InstrumentId = "sc2601".parse().unwrap();
        assert!(sc.splits_close_offsets());

        let ma: InstrumentId = "MA605".parse().unwrap();
        assert!(!ma.splits_close_offsets());
    }
}
