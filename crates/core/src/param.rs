//! 策略参数值：数字或文本。
//!
//! 脚本参数不止窗口、阈值这类数字：合约代码、方向、枚举名都是字符串。
//! 统一用 [`ParamValue`] 承载，扫参网格仍是纯数字（`ParamGrid` 保持 `f64`），
//! 文本参数不参与寻优。

use std::fmt;

use serde::{Deserialize, Serialize};

/// 单个策略参数值。
///
/// serde 用 `untagged`：JSON 里 `5` 反序列化为 [`ParamValue::Number`]、
/// `"rb"` 反序列化为 [`ParamValue::Text`]，旧实例里的纯数字参数可直接加载。
/// 布尔语义由脚本用 0/1 表达，不单独设类型。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ParamValue {
    /// 数值参数：窗口、阈值、手数等，可被扫参覆盖。
    Number(f64),
    /// 文本参数：合约代码、方向、枚举名等，扫参时保持不变。
    Text(String),
}

impl ParamValue {
    /// 数值视图；文本参数返回 `None`。
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            ParamValue::Number(v) => Some(*v),
            ParamValue::Text(_) => None,
        }
    }

    /// 文本视图；数字参数返回 `None`。
    pub fn as_str(&self) -> Option<&str> {
        match self {
            ParamValue::Number(_) => None,
            ParamValue::Text(s) => Some(s),
        }
    }

    pub fn is_number(&self) -> bool {
        matches!(self, ParamValue::Number(_))
    }

    pub fn is_text(&self) -> bool {
        matches!(self, ParamValue::Text(_))
    }
}

impl From<f64> for ParamValue {
    fn from(v: f64) -> Self {
        ParamValue::Number(v)
    }
}

impl From<i64> for ParamValue {
    fn from(v: i64) -> Self {
        ParamValue::Number(v as f64)
    }
}

impl From<bool> for ParamValue {
    fn from(v: bool) -> Self {
        ParamValue::Number(if v { 1.0 } else { 0.0 })
    }
}

impl From<&str> for ParamValue {
    fn from(v: &str) -> Self {
        ParamValue::Text(v.to_string())
    }
}

impl From<String> for ParamValue {
    fn from(v: String) -> Self {
        ParamValue::Text(v)
    }
}

impl fmt::Display for ParamValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ParamValue::Number(v) => write!(f, "{v}"),
            ParamValue::Text(s) => f.write_str(s),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_numbers_deserialize_as_number() {
        // 旧实例 JSON 里的纯数字必须继续解析为 Number，否则升级即坏档。
        let v: ParamValue = serde_json::from_str("12").unwrap();
        assert_eq!(v, ParamValue::Number(12.0));
        let v: ParamValue = serde_json::from_str("\"SHFE.rb\"").unwrap();
        assert_eq!(v, ParamValue::Text("SHFE.rb".into()));
    }

    #[test]
    fn views_are_disjoint() {
        assert_eq!(ParamValue::Number(3.0).as_f64(), Some(3.0));
        assert_eq!(ParamValue::Number(3.0).as_str(), None);
        assert_eq!(ParamValue::Text("x".into()).as_f64(), None);
        assert_eq!(ParamValue::Text("x".into()).as_str(), Some("x"));
        assert_eq!(ParamValue::from(true), ParamValue::Number(1.0));
    }
}
