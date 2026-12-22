//! 全局状态：产品包装共享 `yixin_desktop::CoreState`，并保留多账户/节点扩展。

use std::ops::Deref;
use std::sync::Arc;

use yixin_core::AccountId;
use yixin_desktop::CoreState;
use yixin_scope_app::modules::StrategyFactoryRegistry;
use yixin_scope_app::{AppConfig, AppPaths, MultiAccountConfig};
use yixin_scope_mod_multi_account::{
    node_md_factory, AccountSession, GlobalRiskGuard, GlobalRiskLimits, GroupJournal, GroupTracker,
    MultiAccountService, NodeEndpoint, NodeRegistry, SharedMdHub, SinkCell, StalePolicy,
};

pub(crate) use yixin_desktop::err;
pub use yixin_scope_app::Product;

pub struct AppState {
    pub(crate) core: CoreState,
    /// 多账户会话注册表：按账户定位会话，主会话也登记在同一条目里。
    pub(crate) multi: Arc<MultiAccountService>,
    /// 群组父单跟踪：父单只存在于编排层，子单靠 `group_tag` 归集。
    pub(crate) group_tracker: Arc<GroupTracker>,
    /// 群组审计日志：请求原文、分配、拒绝原因与终态追加写 JSONL。
    pub(crate) group_journal: Arc<GroupJournal>,
    /// 全局风控闸（L2）：跨账户频率、保证金比、日亏损与单组预算。
    pub(crate) global_risk: Arc<GlobalRiskGuard>,
    /// 共享行情枢纽：同一前置/券商的多个账户复用一条行情连接。
    pub(crate) md_hub: Arc<SharedMdHub>,
    /// 交易节点表：账户按 `accounts[].node` 归属，未归属的走本机直连。
    pub(crate) nodes: Arc<NodeRegistry>,
    /// 事件出口：后台会话线程通过它向前端推送快照/错误/状态。
    pub(crate) sink: Arc<SinkCell>,
}

impl AppState {
    pub fn new(registry: Arc<StrategyFactoryRegistry>) -> Self {
        let core = CoreState::new(Product::Scope, registry);
        let config = core.config();
        let multi_cfg = config.multi_account.clone();
        let sink = SinkCell::new();
        let nodes = NodeRegistry::new(node_endpoints(&config, &core.paths));
        let md_hub = SharedMdHub::with_factory(
            node_md_factory(core.specs(), core.calendar(), Arc::clone(&nodes)),
            multi_cfg.tick_queue,
            sink.clone(),
        );
        let multi = Arc::new(MultiAccountService::new());
        multi.set_default_account(
            multi_cfg
                .default_account
                .as_deref()
                .and_then(|name| AccountId::new(name).ok()),
        );
        // 全局闸阈值来自配置：元 → 分，0 表示该条规则关闭。
        let global_risk_limits = GlobalRiskLimits {
            max_orders_per_sec: multi_cfg.global_risk.max_orders_per_sec,
            max_gross_margin_pct: multi_cfg.global_risk.max_gross_margin_pct,
            max_daily_loss: yixin_core::Money(
                (multi_cfg.global_risk.max_daily_loss_yuan.max(0.0) * 100.0).round() as i64,
            ),
            max_group_lots: multi_cfg.global_risk.max_group_lots,
        };
        let group_journal = Arc::new(GroupJournal::new(core.paths.logs_dir()));
        AppState {
            core,
            multi,
            group_tracker: Arc::new(GroupTracker::new()),
            group_journal,
            global_risk: Arc::new(GlobalRiskGuard::new(global_risk_limits)),
            md_hub,
            nodes,
            sink,
        }
    }

    pub fn core(&self) -> &CoreState {
        &self.core
    }

    /// 配置保存后同步到共享核心与节点表（账户归属可能变化）。
    pub(crate) fn apply_config(&self, config: &AppConfig) {
        self.nodes
            .replace(node_endpoints(config, &self.core.paths));
        self.core.apply_config(config);
    }

    /// 多账户配置：共享行情分组、断流策略与默认账户都从这里取。
    pub(crate) fn multi_config(&self) -> MultiAccountConfig {
        self.config().multi_account
    }

    /// 断流动作：配置字符串在解析期已校验，这里只做枚举映射。
    pub(crate) fn stale_policy(&self) -> StalePolicy {
        match self.multi_config().stale_action() {
            yixin_scope_app::config::StaleAction::Alert => StalePolicy::Alert,
            yixin_scope_app::config::StaleAction::BlockOpen => StalePolicy::BlockOpen,
            yixin_scope_app::config::StaleAction::Halt => StalePolicy::Halt,
        }
    }

    /// 按账户定位会话：`None` 走主会话/默认账户，`Some` 必须精确命中。
    ///
    /// 找不到时直接报错而不是回落到别的账户：一条报单落到错误账户上，
    /// 比命令失败严重得多。
    pub(crate) fn session(&self, account: Option<&str>) -> Result<Arc<AccountSession>, String> {
        self.multi.resolve(account)
    }
}

impl Deref for AppState {
    type Target = CoreState;

    fn deref(&self) -> &Self::Target {
        &self.core
    }
}

impl yixin_desktop::commands::strategy_trading::TradingSessions for AppState {
    fn find_trading<T, F>(&self, account: Option<&str>, f: F) -> Result<Option<T>, String>
    where
        F: FnOnce(&yixin_scope_mod_strategy_trading::TradingService) -> Result<T, String>,
    {
        match self.multi.find(account) {
            Some(session) => session.service(f).map(Some),
            None => Ok(None),
        }
    }
}

/// 配置里的节点段 → 可拨号的节点表。
///
/// 未启用或缺 `endpoint` 的节点不进表：账户若指向它，启动会话时会得到
/// 「节点未配置」的明确错误，而不是静默回落到本机直连（那会把出口合并回去）。
/// `tls = true` 的节点带上证书目录，主控与节点从同一个目录各取自己那份材料。
fn node_endpoints(config: &AppConfig, paths: &AppPaths) -> Vec<NodeEndpoint> {
    config
        .nodes
        .iter()
        .filter(|n| n.enabled)
        .filter(|n| !n.id.trim().is_empty() && !n.endpoint.trim().is_empty())
        .map(|n| {
            let endpoint = NodeEndpoint::new(n.id.trim(), n.endpoint.trim(), n.token.trim());
            if n.tls {
                endpoint.with_tls_dir(n.tls_dir(paths))
            } else {
                endpoint
            }
        })
        .collect()
}
