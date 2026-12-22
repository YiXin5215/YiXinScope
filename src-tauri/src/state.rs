//! 全局状态与共享辅助：`AppState`、错误转换与实时 K 线落盘。

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use chrono::NaiveDateTime;
use yixin_core::{AccountId, RuntimeCounters, TradingCalendar};
use yixin_data::InstrumentSpecs;
use yixin_scope_app::modules::StrategyFactoryRegistry;
use yixin_scope_app::{
    load_calendar, AppConfig, AppPaths, DataHub, MultiAccountConfig, Product, SessionRequest,
};
use yixin_engine::LiveConfig;
use yixin_gateway_ctp::MdGateway;
use yixin_scope_mod_multi_account::{
    node_md_factory, AccountSession, GlobalRiskGuard, GlobalRiskLimits, GroupJournal, GroupTracker,
    MultiAccountService, NodeEndpoint, NodeRegistry, SharedMdHub, SinkCell, StalePolicy,
};
#[cfg(feature = "strategy")]
use yixin_scope_mod_strategy_trading::StrategyService;
use yixin_scope_mod_strategy_trading::{BacktestService, TradingService};

pub struct AppState {
    pub(crate) paths: AppPaths,
    /// 策略工厂注册表：回测与实盘共用同一份模块装配结果。
    pub(crate) registry: Arc<StrategyFactoryRegistry>,
    pub(crate) config: Mutex<AppConfig>,
    /// 全局数据中枢：统一数据服务、修订号与配置/规格热更新。
    pub(crate) hub: Arc<DataHub>,
    /// 主会话槽位（模拟盘 / 默认账户）：无账户参数的旧命令从这里取。
    pub(crate) trading: Arc<Mutex<Option<TradingService>>>,
    /// 停止标志：模拟盘回放线程与 CTP 交易会话共用。
    pub(crate) trading_stop: Arc<AtomicBool>,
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
    /// 已启动的 CTP 行情网关（同一时间只允许一个订阅）。
    pub(crate) md: Mutex<Option<MdGateway>>,
    pub(crate) md_stop: Arc<AtomicBool>,
    /// 运行指标：引擎、行情线程与数据层共用同一组原子计数器。
    pub(crate) counters: Arc<RuntimeCounters>,
    /// 回测取消标志：进度回调每约 1% 检查一次，置位后引擎立即返回取消错误。
    pub(crate) backtest_cancel: Arc<AtomicBool>,
    /// 最近一条行情 tick 的本地接收时刻：系统自检的「最新 tick 距今秒数」。
    pub(crate) last_tick_at: Arc<Mutex<Option<NaiveDateTime>>>,
    /// 启动配置解析错误：文件缺失回落默认值是设计行为，解析/IO 失败则记在这里。
    ///
    /// 回落默认配置后按默认保证金与手续费算账等同于静默错账，因此这个值
    /// 非空时启动交易会话会被直接拒绝，必须先修正配置文件并重启。
    config_error: Option<String>,
}

impl AppState {
    pub fn new(registry: Arc<StrategyFactoryRegistry>) -> Self {
        let paths = AppPaths::discover_for_gui(Product::Scope);
        let _ = paths.ensure_dirs();
        // 文件缺失回落默认/内置表是设计行为；只有解析与 IO 错误才算启动配置错误。
        let mut config_errors: Vec<String> = Vec::new();
        let config = match AppConfig::load_or_default(paths.app_config_file()) {
            Ok(config) => config,
            Err(e) => {
                config_errors.push(format!("app.toml 解析失败：{e}"));
                AppConfig::default()
            }
        };
        let calendar = match load_calendar(paths.calendar_file()) {
            Ok(calendar) => calendar,
            Err(e) => {
                config_errors.push(format!("trading_calendar.toml 解析失败：{e}"));
                TradingCalendar::default()
            }
        };
        let specs = match InstrumentSpecs::load_or_builtin(paths.config_file("instruments.toml")) {
            Ok(specs) => specs,
            Err(e) => {
                config_errors.push(format!("instruments.toml 解析失败：{e}"));
                InstrumentSpecs::new()
            }
        };
        let config_error = if config_errors.is_empty() {
            None
        } else {
            let joined = config_errors.join("；");
            tracing::error!(error = %joined, "启动配置解析失败，已回落默认值，交易会话将被拒绝启动");
            Some(joined)
        };
        let specs = Arc::new(specs);
        let hub = Arc::new(DataHub::with_calendar(
            paths.clone(),
            &config,
            specs.clone(),
            calendar.clone(),
        ));
        // 运行指标注册全局：`BarStore` 写盘耗时等数据层埋点从这里取。
        let counters = Arc::new(RuntimeCounters::new());
        yixin_core::install_global(counters.clone());
        // 共享行情枢纽按配置建一次：多账户在运行中接入时沿用同一份规格与日历。
        let multi_cfg = config.multi_account.clone();
        let sink = SinkCell::new();
        // 节点表与行情枢纽共用一份：账户退出主控本机直连时，行情也必须从
        // 同一台节点出去，否则报单与行情分处两个出口，反而更容易被关联。
        let nodes = NodeRegistry::new(node_endpoints(&config, &paths));
        let md_hub = SharedMdHub::with_factory(
            node_md_factory(specs.clone(), calendar.clone(), Arc::clone(&nodes)),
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
        let group_journal = Arc::new(GroupJournal::new(paths.logs_dir()));
        AppState {
            paths,
            registry,
            config: Mutex::new(config),
            hub,
            trading: Arc::new(Mutex::new(None)),
            trading_stop: Arc::new(AtomicBool::new(false)),
            multi,
            group_tracker: Arc::new(GroupTracker::new()),
            group_journal,
            global_risk: Arc::new(GlobalRiskGuard::new(global_risk_limits)),
            md_hub,
            nodes,
            sink,
            md: Mutex::new(None),
            md_stop: Arc::new(AtomicBool::new(false)),
            counters,
            last_tick_at: Arc::new(Mutex::new(None)),
            backtest_cancel: Arc::new(AtomicBool::new(false)),
            config_error,
        }
    }

    pub fn paths(&self) -> &AppPaths {
        &self.paths
    }

    /// 启动配置解析错误（无错误时为 `None`）：交易会话启动前必须检查。
    pub(crate) fn config_error(&self) -> Option<&str> {
        self.config_error.as_deref()
    }

    /// 合约规格：与数据中枢同源，热替换只需写 Hub。
    pub(crate) fn specs(&self) -> Arc<InstrumentSpecs> {
        self.hub.specs()
    }

    /// 交易日历：与数据中枢同源，避免两处各存一份。
    pub(crate) fn calendar(&self) -> TradingCalendar {
        self.hub.calendar()
    }

    pub(crate) fn config(&self) -> AppConfig {
        self.config.lock().map(|c| c.clone()).unwrap_or_default()
    }

    pub(crate) fn data(&self) -> yixin_scope_app::DataService {
        self.hub.data()
    }

    pub(crate) fn backtest(&self) -> BacktestService {
        BacktestService::with_calendar(
            self.paths.clone(),
            self.specs(),
            self.config(),
            self.calendar(),
        )
        .with_registry(self.registry.clone())
    }

    /// 策略源码服务：仅策略端（CTA）使用。
    #[cfg(feature = "strategy")]
    pub(crate) fn strategies(&self) -> StrategyService {
        StrategyService::new(self.paths.clone())
    }

    /// 品种规格写盘后热替换内存表，避免重启才能生效。
    pub(crate) fn reload_specs(&self) -> Result<(), String> {
        let path = self.paths.config_file("instruments.toml");
        let reloaded = Arc::new(InstrumentSpecs::load_or_builtin(&path).map_err(err)?);
        self.hub.replace_specs(reloaded);
        Ok(())
    }

    /// 配置保存后同步到数据中枢（数据根目录、读缓存与 tick 落盘目标），避免改配置要重启。
    pub(crate) fn apply_config(&self, config: &AppConfig) {
        if let Ok(mut guard) = self.config.lock() {
            *guard = config.clone();
        }
        self.nodes.replace(node_endpoints(config, &self.paths));
        self.hub.apply_config(config);
    }

    /// 会话启动的资金/滑点与驱动周期：映射逻辑在 `yixin_scope_app::live_config`，壳层只传状态。
    ///
    /// `account` 为会话归属账户名：账户配置了 `risk` 时覆盖全局风控阈值。
    pub(crate) fn live_config_session(
        &self,
        req: &SessionRequest,
        bar_period: yixin_core::Timeframe,
        account: Option<&str>,
    ) -> LiveConfig {
        yixin_scope_app::live_config(
            &self.config(),
            &self.paths,
            &self.calendar(),
            &self.counters,
            req.initial_balance,
            req.slippage_ticks,
            bar_period,
            account,
            Product::Scope,
        )
    }

    pub(crate) fn trading_ref(
        &self,
    ) -> Result<std::sync::MutexGuard<'_, Option<TradingService>>, String> {
        self.trading
            .lock()
            .map_err(|_| "交易服务状态损坏（锁中毒）".to_string())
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

pub(crate) fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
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

/// 把已合成的 1 分钟 K 线写入数据目录；并发保护在 [`yixin_data::BarStore`] 内部。
pub(crate) fn append_live_bar(store: &yixin_data::BarStore, bar: &yixin_core::Bar) {
    if let Err(e) = store.append(&bar.instrument, "1m", std::slice::from_ref(bar)) {
        // 落盘失败不能只落一条 warn：会话继续跑但数据静默断档，必须计数上报。
        if let Some(counters) = yixin_core::global_counters() {
            counters.inc_live_bar_write_failures();
        }
        tracing::warn!(error = %e, instrument = %bar.instrument, "tick 合成 K 线落盘失败");
    }
}
