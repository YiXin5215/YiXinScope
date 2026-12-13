//! 多账户身份类型：账户标识、跨账户订单号与服务边界事件包装。
//!
//! 与 [`crate::Account`]（资金快照，见 `account.rs`）严格区分：本模块只回答
//! 「这条数据属于哪个账户」，不携带任何资金语义，也不与既有 `Account` 合并。
//!
//! [`AccountId`] 直接复用配置 `[[accounts]].name` 作为唯一键；目录名与事件名
//! 所需的 ASCII 安全名由 `flow_tag` 另行派生，不在本类型内做转换，避免同一
//! 账户在不同位置出现两种写法。

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::error::{CoreError, Result};
use crate::event::Event;
use crate::order::OrderId;

/// 账户标识的最大字符数（中文名按字符计，不按字节）。
pub const MAX_ACCOUNT_ID_LEN: usize = 64;

/// 账户唯一键，取值即配置 `[[accounts]].name`。
///
/// 校验规则（构造期一次校验，之后可安全当作目录/事件名片段使用）：
/// - 非空，且首尾不含空白；
/// - 长度不超过 [`MAX_ACCOUNT_ID_LEN`] 个字符；
/// - 不含控制字符，以及路径分隔符 `/`、`\` 和事件名分隔符 `:`。
///
/// 允许中文与中间空格：账户名是给人看的，ASCII 安全化由 `flow_tag` 负责。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, ts_rs::TS)]
pub struct AccountId(String);

impl AccountId {
    /// 校验并构造账户标识；非法输入返回 [`CoreError::InvalidArgument`]。
    pub fn new(raw: impl Into<String>) -> Result<Self> {
        let raw = raw.into();
        Self::validate(&raw)?;
        Ok(AccountId(raw))
    }

    /// 校验规则见类型文档；`new` 与反序列化共用同一份规则。
    fn validate(raw: &str) -> Result<()> {
        if raw.is_empty() {
            return Err(CoreError::InvalidArgument("账户标识不能为空".into()));
        }
        if raw.trim() != raw {
            return Err(CoreError::InvalidArgument(format!(
                "账户标识首尾不能为空白: {raw:?}"
            )));
        }
        if raw.chars().count() > MAX_ACCOUNT_ID_LEN {
            return Err(CoreError::InvalidArgument(format!(
                "账户标识超过 {MAX_ACCOUNT_ID_LEN} 个字符: {raw}"
            )));
        }
        if let Some(ch) = raw
            .chars()
            .find(|c| c.is_control() || matches!(c, '/' | '\\' | ':'))
        {
            return Err(CoreError::InvalidArgument(format!(
                "账户标识含非法字符 {ch:?}: {raw}"
            )));
        }
        Ok(())
    }

    /// 借用内部字符串（日志、事件名、目录键）。
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// 取出内部字符串（持久化、移交所有权时使用）。
    pub fn into_inner(self) -> String {
        self.0
    }
}

impl fmt::Display for AccountId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for AccountId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl FromStr for AccountId {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self> {
        AccountId::new(s)
    }
}

impl TryFrom<&str> for AccountId {
    type Error = CoreError;

    fn try_from(value: &str) -> Result<Self> {
        AccountId::new(value)
    }
}

impl TryFrom<String> for AccountId {
    type Error = CoreError;

    fn try_from(value: String) -> Result<Self> {
        AccountId::new(value)
    }
}

impl Serialize for AccountId {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for AccountId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        AccountId::new(raw).map_err(serde::de::Error::custom)
    }
}

/// 跨账户订单引用：账户标识 + 会话内订单号。
///
/// 只在编排层（群组跟踪、审计、展示）使用，不进入引擎；引擎内仍是
/// [`crate::OrderId`]（`u64`），因此既有撮合/账本/流水零改动。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, ts_rs::TS)]
pub struct GlobalOrderId {
    /// 账户（会话）标识。
    pub account: AccountId,
    /// 该账户会话内分配的订单号。
    pub local: OrderId,
}

/// 服务边界事件包装：给引擎 [`Event`] 补上账户维度。
///
/// 引擎事件枚举本身不序列化、也不带账户字段；会话事件泵在边界处套一层，
/// 保证每个事件都能定位到唯一账户，避免多会话订阅串台。
#[derive(Debug, Clone)]
pub struct SessionEvent {
    /// 事件所属账户。
    pub account: AccountId,
    /// 引擎/会话原始事件。
    pub event: Event,
}

impl SessionEvent {
    /// 包装一条账户事件。
    pub fn new(account: AccountId, event: Event) -> Self {
        SessionEvent { account, event }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_ascii_and_chinese_names() {
        for raw in ["acct-a", "simnow_01", "账户A", "账户 A"] {
            let id = AccountId::new(raw).expect("合法账户标识应通过校验");
            assert_eq!(id.as_str(), raw);
            assert_eq!(id.to_string(), raw);
            assert_eq!(id.as_ref(), raw);
        }
    }

    #[test]
    fn rejects_invalid_names() {
        for raw in ["", "   ", " acct", "acct ", "a/b", "a\\b", "a:b", "a\nb"] {
            assert!(
                AccountId::new(raw).is_err(),
                "非法账户标识不应通过校验: {raw:?}"
            );
        }
        let long = "账".repeat(MAX_ACCOUNT_ID_LEN + 1);
        assert!(AccountId::new(long).is_err());
        let edge = "账".repeat(MAX_ACCOUNT_ID_LEN);
        assert!(AccountId::new(edge).is_ok());
    }

    #[test]
    fn serde_roundtrip_and_validation() {
        let id = AccountId::new("acct-a").expect("合法账户标识");
        let json = serde_json::to_string(&id).expect("序列化账户标识");
        assert_eq!(json, "\"acct-a\"");
        let back: AccountId = serde_json::from_str(&json).expect("反序列化账户标识");
        assert_eq!(back, id);

        // 反序列化走同一份校验规则，非法值直接拒绝。
        assert!(serde_json::from_str::<AccountId>("\"\"").is_err());
        assert!(serde_json::from_str::<AccountId>("\"a:b\"").is_err());
    }

    #[test]
    fn global_order_id_roundtrip() {
        let gid = GlobalOrderId {
            account: AccountId::new("acct-b").expect("合法账户标识"),
            local: 42,
        };
        let json = serde_json::to_string(&gid).expect("序列化跨账户订单号");
        assert_eq!(json, "{\"account\":\"acct-b\",\"local\":42}");
        let back: GlobalOrderId = serde_json::from_str(&json).expect("反序列化跨账户订单号");
        assert_eq!(back, gid);
        assert_eq!(back.local, 42);
    }

    #[test]
    fn session_event_keeps_account_and_payload() {
        let account = AccountId::new("acct-c").expect("合法账户标识");
        let ev = SessionEvent::new(account.clone(), Event::Stop);
        assert_eq!(ev.account, account);
        assert!(matches!(ev.event, Event::Stop));
    }
}
