//! 品种基本面（`config/products.toml`）。
//!
//! 与 [`crate::specs`] 分工：合约规格（tick/乘数/保证金/费率）参与回测与交易
//! 计算，基本面（板块、报价单位、合约月份、交割方式…）只用于展示与选品，
//! 因此单独成文件，避免被 CTP 合约表刷新覆盖。

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::{DataError, Result};

/// 单个品种的基本面信息；除 `code` 外都可以留空。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProductInfo {
    /// 品种代码，如 `rb`、`MA`。
    pub code: String,
    /// 板块，如「黑色系」「有色金属」。
    pub category: String,
    /// 报价单位，如「元/吨」。
    pub quote_unit: String,
    /// 合约月份，如「1-12月」。
    pub contract_months: String,
    /// 最后交易日规则。
    pub last_trading_day: String,
    /// 交割方式，如「实物交割」。
    pub delivery: String,
    /// 品种简介与基本面备注。
    pub description: String,
}

#[derive(Debug, Clone, Default)]
pub struct ProductInfos {
    by_code: BTreeMap<String, ProductInfo>,
}

#[derive(Deserialize)]
struct ProductFile {
    #[serde(default)]
    product: Vec<ProductInfo>,
}

#[derive(Serialize)]
struct ProductFileOut<'a> {
    product: Vec<&'a ProductInfo>,
}

impl ProductInfos {
    /// 文件不存在时返回空表（基本面不是交易必需项）。
    pub fn load_or_default(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if !path.exists() {
            return Ok(ProductInfos::default());
        }
        let text = std::fs::read_to_string(path)?;
        let file: ProductFile = toml::from_str(&text).map_err(|e| DataError::Toml {
            path: path.display().to_string(),
            source: e,
        })?;
        let mut infos = ProductInfos::default();
        for info in file.product {
            infos.insert(info);
        }
        Ok(infos)
    }

    pub fn insert(&mut self, info: ProductInfo) {
        if info.code.is_empty() {
            return;
        }
        self.by_code.insert(info.code.clone(), info);
    }

    pub fn get(&self, code: &str) -> Option<&ProductInfo> {
        self.by_code.get(code)
    }

    pub fn all(&self) -> impl Iterator<Item = &ProductInfo> {
        self.by_code.values()
    }

    pub fn save(&self, path: impl AsRef<Path>) -> Result<()> {
        let path = path.as_ref();
        let text = toml::to_string_pretty(&ProductFileOut {
            product: self.by_code.values().collect(),
        })
        .map_err(|e| DataError::Schema(format!("品种基本面序列化失败: {e}")))?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, text)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_file_loads_empty() {
        let dir = tempfile::tempdir().unwrap();
        let infos = ProductInfos::load_or_default(dir.path().join("products.toml")).unwrap();
        assert!(infos.all().next().is_none());
    }

    #[test]
    fn save_and_reload_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config/products.toml");
        let mut infos = ProductInfos::default();
        infos.insert(ProductInfo {
            code: "rb".into(),
            category: "黑色系".into(),
            quote_unit: "元/吨".into(),
            contract_months: "1-12月".into(),
            ..ProductInfo::default()
        });
        infos.insert(ProductInfo {
            code: "AP".into(),
            category: "农产品".into(),
            ..ProductInfo::default()
        });
        infos.save(&path).unwrap();

        let reloaded = ProductInfos::load_or_default(&path).unwrap();
        let rb = reloaded.get("rb").unwrap();
        assert_eq!(rb.category, "黑色系");
        assert_eq!(rb.contract_months, "1-12月");
        assert_eq!(rb.delivery, "");
        assert_eq!(reloaded.all().count(), 2);
    }
}
