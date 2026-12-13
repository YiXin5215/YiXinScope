//! 群组下单（一带多 / 批量）的纯数据契约。
//!
//! 本模块只描述「怎么分、分给谁、分多少」，不含任何服务层或引擎逻辑：
//! 分配算法、逐户预检、软拒单处理与父单跟踪都在 P3 的 `GroupFanOut` 中实现。
//! 放进 `core` 是因为 UI、服务层与审计日志都要共用同一份请求形状。
//!
//! 边界约定：
//! - 父单只存在于编排层与审计日志，`group_tag` 通过既有 `OrderRequest.combo`
//!   继承到子单，不新增订单字段；
//! - 子单归属由「进入哪个账户会话」决定，请求里不出现账户级路由字段。

use serde::{Deserialize, Serialize};

use crate::identity::AccountId;
use crate::instrument::InstrumentId;
use crate::order::{Direction, Offset, OrderType};
use crate::price::Price;

/// 固定权重策略里单个账户的权重项。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
pub struct AccountWeight {
    /// 账户标识。
    pub account: AccountId,
    /// 相对权重（非负）；分配前按权重和归一。
    pub weight: u32,
}

/// 逐账户手数项：`Manual` 的每户手数、`PositionDelta` 的目标净持仓共用。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
pub struct AccountQty {
    /// 账户标识。
    pub account: AccountId,
    /// 手数；`PositionDelta` 下为目标净持仓（带符号，空头为负）。
    pub qty: i64,
}

/// 一带多 / 群组分配策略。
///
/// 各策略的取整与边界规则见架构方案 §5.3；这里只定义形状，
/// 手数为 0 或缺少必要输入时由服务层拒绝，不做隐式推断。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AllocationPolicy {
    /// 等手数：`total_qty / n`，余数按账户顺序逐户 +1。
    EqualLots,
    /// 按各账户可用资金比例分配，手数按 1 手取整。
    CapitalRatio,
    /// 按「目标净持仓 − 当前净持仓」配平，必须携带 `target_positions`。
    PositionDelta,
    /// 配置给定的固定权重（权重和归一到 100%）。
    FixedWeights {
        /// 逐账户权重。
        weights: Vec<AccountWeight>,
    },
    /// UI 逐账户手动指定手数。
    Manual,
}

/// 群组下单请求（UI / 服务层 → `GroupFanOut`）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ts_rs::TS)]
pub struct GroupOrderRequest {
    /// 交易合约。
    #[ts(type = "string")]
    pub instrument: InstrumentId,
    /// 买卖方向。
    pub direction: Direction,
    /// 开平标志。
    pub offset: Offset,
    /// 委托价（tick 整数）；市价单为空。
    pub price: Option<Price>,
    /// 委托类型。
    pub order_type: OrderType,
    /// 参与本次群组的账户清单。
    pub accounts: Vec<AccountId>,
    /// 分配策略。
    pub policy: AllocationPolicy,
    /// 计划总手数：`EqualLots` / `CapitalRatio` 使用。
    #[serde(default)]
    pub total_qty: Option<i64>,
    /// 逐账户手数：`Manual` 使用。
    #[serde(default)]
    pub per_account: Option<Vec<AccountQty>>,
    /// 逐账户目标净持仓（带符号）：`PositionDelta` 使用。
    ///
    /// 缺失或账户不在表内时整单拒绝，不猜目标仓位（防止反向开仓）。
    #[serde(default)]
    pub target_positions: Option<Vec<AccountQty>>,
    /// 父单标签：子单继承到 `OrderRequest.combo`，用于组账本归集与审计回溯。
    pub group_tag: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(raw: &str) -> AccountId {
        AccountId::new(raw).expect("合法账户标识")
    }

    fn base(policy: AllocationPolicy) -> GroupOrderRequest {
        GroupOrderRequest {
            instrument: "SHFE.rb2601".parse().expect("合法合约代码"),
            direction: Direction::Buy,
            offset: Offset::Open,
            price: Some(Price(3000)),
            order_type: OrderType::Limit,
            accounts: vec![account("acct-a"), account("acct-b")],
            policy,
            total_qty: Some(6),
            per_account: None,
            target_positions: None,
            group_tag: "grp-001".into(),
        }
    }

    #[test]
    fn policies_roundtrip() {
        let policies = [
            AllocationPolicy::EqualLots,
            AllocationPolicy::CapitalRatio,
            AllocationPolicy::PositionDelta,
            AllocationPolicy::FixedWeights {
                weights: vec![
                    AccountWeight {
                        account: account("acct-a"),
                        weight: 3,
                    },
                    AccountWeight {
                        account: account("acct-b"),
                        weight: 1,
                    },
                ],
            },
            AllocationPolicy::Manual,
        ];
        for policy in policies {
            let req = base(policy.clone());
            let json = serde_json::to_string(&req).expect("序列化群组下单请求");
            let back: GroupOrderRequest =
                serde_json::from_str(&json).expect("反序列化群组下单请求");
            assert_eq!(back, req, "策略 {policy:?} 往返不一致");
        }
    }

    #[test]
    fn policy_tag_is_snake_case() {
        let json = serde_json::to_string(&base(AllocationPolicy::PositionDelta))
            .expect("序列化群组下单请求");
        assert!(json.contains("\"kind\":\"position_delta\""), "{json}");
        let json = serde_json::to_string(&base(AllocationPolicy::FixedWeights {
            weights: vec![AccountWeight {
                account: account("acct-a"),
                weight: 1,
            }],
        }))
        .expect("序列化群组下单请求");
        assert!(json.contains("\"kind\":\"fixed_weights\""), "{json}");
    }

    #[test]
    fn optional_inputs_default_to_none() {
        // 只给必需字段：可选输入缺省为空，服务层据此拒绝缺少必要输入的策略。
        let json = r#"{
            "instrument": "SHFE.rb2601",
            "direction": "buy",
            "offset": "open",
            "price": null,
            "order_type": "market",
            "accounts": ["acct-a"],
            "policy": {"kind": "manual"},
            "group_tag": "grp-002"
        }"#;
        let req: GroupOrderRequest = serde_json::from_str(json).expect("缺省字段反序列化");
        assert!(req.total_qty.is_none());
        assert!(req.per_account.is_none());
        assert!(req.target_positions.is_none());
        assert_eq!(req.group_tag, "grp-002");
    }

    #[test]
    fn per_account_and_target_positions_roundtrip() {
        let mut req = base(AllocationPolicy::Manual);
        req.per_account = Some(vec![
            AccountQty {
                account: account("acct-a"),
                qty: 2,
            },
            AccountQty {
                account: account("acct-b"),
                qty: 4,
            },
        ]);
        req.target_positions = Some(vec![AccountQty {
            account: account("acct-b"),
            qty: -3,
        }]);
        let json = serde_json::to_string(&req).expect("序列化群组下单请求");
        let back: GroupOrderRequest = serde_json::from_str(&json).expect("反序列化群组下单请求");
        assert_eq!(back, req);
        assert_eq!(
            back.target_positions
                .as_ref()
                .and_then(|v| v.first())
                .map(|item| item.qty),
            Some(-3)
        );
    }
}
