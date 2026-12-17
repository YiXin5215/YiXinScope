//! 交易会话：模拟盘回放、CTP 实盘启停与会话快照轮询（多账户）。
//!
//! 会话对象统一由 `yixin_scope_mod_multi_account` 管理：
//! - 主会话（模拟盘 / 无账户参数的旧调用）占用 `state.trading` 槽位；
//! - CTP 账户会话各自持有独立槽位，并在注册表里按 [`AccountId`] 索引；
//! - 行情连接由共享行情枢纽按「前置 + 券商 + 环境」合并，账户之间只做扇出。

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tauri::State;
use yixin_scope_app::SessionRequest;
use yixin_core::AccountId;
use yixin_scope_engine::LiveSnapshot;
use yixin_scope_gateway_ctp::CtpTdConfig;
use yixin_scope_mod_multi_account::{
    AccountSession, CtpSessionOptions, MdAttachConfig, MdGroupInfo, StopReport, TradingPoll,
    TradingSnapshot,
};
use yixin_scope_mod_strategy_trading::{PositionStore, ReconcileReport, SessionSlot, TradingService};

#[cfg(feature = "strategy")]
use super::instances::{restore_instances, session_instruments};
use crate::startup::flow_tag;
use crate::state::{err, AppState};

/// 会话订阅清单：并入已保存实例的合约。
#[cfg(feature = "strategy")]
fn session_codes(state: &AppState, req: &SessionRequest) -> Vec<String> {
    session_instruments(state, req)
}

#[cfg(not(feature = "strategy"))]
fn session_codes(_state: &AppState, req: &SessionRequest) -> Vec<String> {
    req.all_instruments()
}

/// 停止会话时等待会话线程退出的上限：CTP 登出与网关释放都算在内。
const STOP_WAIT: Duration = Duration::from_secs(8);

/// 回放/实盘共用的一段展示标签：`实盘 CTP · simnow-第一套` / `模拟盘`。
fn session_label(mode: &str, account: Option<&str>) -> String {
    let mode = if mode == "ctp" {
        "实盘 CTP"
    } else {
        "模拟盘"
    };
    match account {
        Some(account) => format!("{mode} · {account}"),
        None => mode.to_string(),
    }
}

fn session_busy_error(service: &TradingService) -> String {
    format!(
        "已有一个交易会话在运行（{}），请先停止会话再启动",
        session_label(service.mode().as_str(), service.account_name())
    )
}

/// 启动前门禁：启动配置解析失败时拒绝新建会话。
///
/// 解析失败会回落默认配置与空规格表，按默认保证金/手续费算账等同于静默错账；
/// 这里直接拒绝，让用户先修正配置文件（改完重启应用生效）。
fn ensure_config_loaded(state: &AppState) -> Result<(), String> {
    match state.config_error() {
        Some(e) => Err(format!(
            "启动配置解析失败，已拒绝启动交易会话（避免按默认参数计算保证金/手续费）：{e}；请修正 config 目录下的文件后重启应用"
        )),
        None => Ok(()),
    }
}

/// 启动前门禁：同一账户已有会话时立即拒绝。
///
/// 必须放在回测预检、策略编译、网关建连之前——否则每次被拒都会白起一个
/// CTP 会话再销毁（登录挤压 + 复用同一套流文件），且错误要等十几秒才弹出。
fn ensure_account_idle(state: &AppState, account: Option<&str>) -> Result<(), String> {
    let running = match account {
        Some(_) => state.multi.resolve(account).ok(),
        None => state.multi.primary(),
    }
    .filter(|session| session.is_running())
    .map(|session| session_label(session.mode().as_str(), session.account_name()));
    match running {
        Some(label) => Err(format!("会话已在运行（{label}），请先停止再启动")),
        None => Ok(()),
    }
}

/// 安装主会话：占位与登记在同一临界区完成，堵住门禁与安装之间的竞态。
///
/// 停止标志复位放在同一临界区内，避免「安装完成、复位之前」的停止指令被覆盖。
fn install_primary_session(
    state: &AppState,
    service: TradingService,
    subscribed: Vec<yixin_core::InstrumentId>,
) -> Result<Arc<AccountSession>, String> {
    {
        let mut guard = state.trading_ref()?;
        if let Some(running) = guard.as_ref() {
            return Err(session_busy_error(running));
        }
        *guard = Some(service);
        state.trading_stop.store(false, Ordering::SeqCst);
    }
    let session = match AccountSession::attach(
        None,
        state.trading.clone(),
        state.trading_stop.clone(),
        state.sink.clone(),
        subscribed,
    ) {
        Ok(session) => session,
        Err(e) => {
            // 登记失败要把槽位清空，否则下次启动会一直报「会话忙」。
            if let Ok(mut guard) = state.trading.lock() {
                *guard = None;
            }
            return Err(err(e));
        }
    };
    if let Err(e) = state.multi.install_primary(session.clone()) {
        // 登记被拒（注册表里仍有运行中的主会话）时同样要清空槽位，避免留下僵尸会话。
        if let Ok(mut guard) = state.trading.lock() {
            *guard = None;
        }
        return Err(err(e));
    }
    Ok(session)
}

/// 模拟盘回放：不连柜台、不报单，只把历史行情喂给会话。
#[tauri::command]
pub(crate) fn start_paper(
    state: State<'_, AppState>,
    req: SessionRequest,
    interval_ms: Option<u64>,
) -> Result<LiveSnapshot, String> {
    ensure_config_loaded(&state)?;
    ensure_account_idle(&state, None)?;
    // 回放周期即引擎的驱动周期：非法取值在起会话前就拒绝，不静默回落 1m。
    let bar_period: yixin_core::Timeframe = req
        .period
        .parse()
        .map_err(|e| format!("回放周期非法: {e}"))?;
    let backtest = state.backtest();
    // 回放计划：`period == "tick"` 走 tick 回放（主合约须有已落盘 tick），
    // 其余周期走 bar 回放——主合约过数据门禁，其余订阅合约缺数据自动跳过；
    // 流速夹取到安全区间。
    let (bars, ticks, interval) = if req.period.trim().eq_ignore_ascii_case("tick") {
        let plan = yixin_scope_mod_strategy_trading::ReplayService::new(backtest)
            .plan_ticks(&req, interval_ms)
            .map_err(err)?;
        (Vec::new(), Some(plan.ticks), plan.interval_ms)
    } else {
        let plan = yixin_scope_mod_strategy_trading::ReplayService::new(backtest)
            .plan(&req, interval_ms)
            .map_err(err)?;
        (plan.bars, None, plan.interval_ms)
    };
    // 会话只回放行情、不建策略；策略实例由 UI 在启动后手动添加。
    // 订阅/回放清单 = 主合约 + 自选 + 已保存实例，缺数据的合约回放时自动跳过。
    let subscribed: Vec<yixin_core::InstrumentId> = session_codes(&state, &req)
        .iter()
        .filter_map(|c| c.parse::<yixin_core::InstrumentId>().ok())
        .collect();
    let service = TradingService::paper(
        state.live_config_session(&req, bar_period, None),
        state.specs(),
    )
    .map_err(err)?
    .with_registry(state.registry.clone())
    .with_position_store(PositionStore::new(state.paths.positions_dir()))
    .with_order_journal(state.paths.orders_dir().join("模拟盘").join("journal"))
    // 合规日志：风控拦截/告警/连接事件按日 JSONL，模拟盘单独目录。
    .with_compliance(state.paths.logs_dir().join("compliance").join("paper"))
    // 风控告警 webhook 外发（配置关闭时为空操作）。
    .with_notify(&state.config().notify, "paper")
    // 实例创建时校验合约可达性：只允许本次会话订阅清单内的合约。
    .with_subscribed(subscribed.clone());
    // 恢复上次会话持久化的策略实例：单条失败只告警，不阻断会话。
    #[cfg(feature = "strategy")]
    restore_instances(&state, &service);
    let initial = service.snapshot();

    let session = install_primary_session(&state, service, subscribed)?;
    session
        .start_paper(bars, ticks.unwrap_or_default(), interval)
        .map_err(err)?;
    Ok(initial)
}

/// 停止会话：置停止标志后等待会话线程真正退出（含 CTP 登出与网关释放）。
///
/// 命令返回即代表会话槽位已释放，前端可以立刻重新启动；否则会出现
/// 「点了停止、界面显示未运行，但再启动仍报已有会话」的窗口期。
/// `account` 为空时停主会话（模拟盘 / 唯一在跑的账户）。
#[tauri::command]
pub(crate) fn stop_trading(
    state: State<'_, AppState>,
    account: Option<String>,
) -> Result<(), String> {
    tracing::info!(account = ?account, "收到停止指令，等待交易会话收尾");
    // 空会话时什么也不做，避免把停止标志留给下一个会话。
    if state.multi.find(account.as_deref()).is_none() {
        return Ok(());
    }
    if !state.multi.stop(account.as_deref(), STOP_WAIT)? {
        tracing::warn!("停止交易会话超时，会话线程仍占用会话槽位");
        return Err(format!(
            "停止超时：会话仍在收尾（{} 秒），请稍后重试",
            STOP_WAIT.as_secs()
        ));
    }
    tracing::info!("交易会话已停止，会话槽位已释放");
    Ok(())
}

/// 停止全部会话：逐个收尾，单个账户超时不影响其他账户。
#[tauri::command]
pub(crate) fn stop_all_trading(state: State<'_, AppState>) -> StopReport {
    state.multi.stop_all(STOP_WAIT)
}

/// 当前会话列表：前端账户面板据此展示各账户状态。
#[tauri::command]
pub(crate) fn list_sessions(
    state: State<'_, AppState>,
) -> Vec<yixin_scope_mod_multi_account::SessionSummary> {
    state.multi.list()
}

/// 共享行情分组诊断：一条连接服务了哪些账户、订阅了什么、丢了多少 tick。
#[tauri::command]
pub(crate) fn md_groups(state: State<'_, AppState>) -> Vec<MdGroupInfo> {
    state.md_hub.groups()
}

/// 启动 CTP 实盘/SimNow 交易会话。
///
/// 交易网关负责报单与回报；行情走共享行情枢纽（同一前置的多账户复用一条
/// 行情连接），用 tick 驱动策略、盯市和风控。资金与持仓以柜台快照为准。
#[tauri::command]
pub(crate) fn start_ctp_trading(
    state: State<'_, AppState>,
    req: SessionRequest,
    account: Option<String>,
) -> Result<LiveSnapshot, String> {
    if !cfg!(feature = "ctp") {
        return Err(
            "当前构建未启用 ctp：请用 npm run build -- --no-bundle --features ctp 重新编译"
                .to_string(),
        );
    }
    ensure_config_loaded(&state)?;
    let id: yixin_core::InstrumentId = req
        .instrument
        .parse()
        .map_err(|e| format!("合约非法 {}: {e}", req.instrument))?;
    if id.is_continuous() {
        return Err(format!(
            "{id} 是主力连续代码，CTP 交易需要具体合约（如 SHFE.rb2601）"
        ));
    }
    // 账户解析：显式指定 > 配置默认账户 > 第一个启用账户。
    let wanted = account
        .clone()
        .or_else(|| state.multi_config().default_account.clone());
    let (account_id, acc) = {
        let config = state.config();
        let acc = config
            .accounts
            .iter()
            .find(|a| a.enabled && wanted.as_deref().is_none_or(|n| a.name == n))
            .ok_or_else(|| match wanted.as_deref() {
                Some(name) => format!("config/app.toml 没有启用且名为「{name}」的 CTP 账户"),
                None => "config/app.toml 没有启用的 CTP 账户：取消注释 [[accounts]] 并填写账户"
                    .to_string(),
            })?;
        let id = AccountId::new(&acc.name).map_err(|e| {
            format!(
                "账户名「{}」不符合标识规则（仅字母/数字/下划线/短横线，且不能为空）：{e}",
                acc.name
            )
        })?;
        (id, acc.clone())
    };
    ensure_account_idle(&state, Some(account_id.as_str()))?;

    // 会话周期决定驱动方式：`tick` 逐笔驱动；日内分钟周期按该周期合成驱动；
    // 日线无法由 tick 合成（日线来自日终聚合），按 1m 驱动并明确告警。
    let requested: yixin_core::Timeframe = req
        .period
        .parse()
        .map_err(|e| format!("会话周期非法: {e}"))?;
    let drive_period = match requested {
        yixin_core::Timeframe::Tick => None,
        yixin_core::Timeframe::D1 => {
            tracing::warn!("CTP 会话不支持日线驱动，本次按 1m 驱动（日线请在回放/回测中使用）");
            Some(yixin_core::Timeframe::M1)
        }
        tf => Some(tf),
    };
    // 落盘口径固定 1m（回放基准）；驱动周期不是 1m 时额外合成一套。
    let synth_periods: Vec<yixin_core::Timeframe> = match drive_period {
        Some(tf) if tf != yixin_core::Timeframe::M1 => {
            vec![yixin_core::Timeframe::M1, tf]
        }
        _ => vec![yixin_core::Timeframe::M1],
    };
    // 回滚开关：`live.bar_synthesis = "legacy"` 时退回旧的单实例合成路径。
    let legacy_synthesis = !state.config().bar_synthesis_per_instrument();

    // 行情必须订阅策略用到的全部合约：漏订的合约永远没有行情，
    // 策略会卡在同步闸门（`legs_in_sync`）上——表现为"会话在跑但一单不下"。
    // 清单 = 主合约 + 自选 + 已保存实例；自动并入的条目可能含主力连续代码，
    // 这类只告警跳过，避免一个自选条目把整个会话拖到起不来。
    let mut md_instruments: Vec<yixin_core::InstrumentId> = Vec::new();
    for code in session_codes(&state, &req) {
        match code.parse::<yixin_core::InstrumentId>() {
            Ok(inst) if !inst.is_continuous() => {
                if !md_instruments.contains(&inst) {
                    md_instruments.push(inst);
                }
            }
            Ok(inst) => tracing::warn!(%inst, "主力连续代码不能用于 CTP 订阅，已跳过"),
            Err(e) => tracing::warn!(instrument = %code, error = %e, "合约非法，已跳过"),
        }
    }

    // CTP 流文件与会话强绑定：按账户分目录，避免复用上一个账户/上次会话的
    // 残留流文件（CTP 会重放旧流，登录与结算确认会明显变慢甚至报错）。
    let tag = flow_tag(&acc.name);
    // 账户归属决定网关形态：配了节点就把柜台连接交给那台机器，否则本机直连。
    // 本机直连才需要凭据；节点账户的口令留在节点本机，主控不持有也不传。
    let node = state.config().node_of_account(&acc.name).cloned();
    let password = acc.effective_password();
    if node.is_none() && password.trim().is_empty() {
        return Err(format!(
            "账户「{}」未提供密码：请设置环境变量 {} 或在账户配置里填写 password",
            acc.name,
            acc.password_env
                .as_deref()
                .filter(|k| !k.trim().is_empty())
                .unwrap_or("YIXIN_CTP_PASSWORD")
        ));
    }
    let live = state.live_config_session(
        &req,
        drive_period.unwrap_or(yixin_core::Timeframe::M1),
        Some(acc.name.as_str()),
    );
    let order_ref_file = state.paths.orders_dir().join("order_ref.json");
    let (service, events): (TradingService, crossbeam_channel::Receiver<yixin_core::Event>) =
        match &node {
            Some(node) => {
                let endpoint = state.nodes.get(node.id.trim()).ok_or_else(|| {
                    format!(
                        "账户「{}」归属节点「{}」，但该节点未启用或未配置 endpoint",
                        acc.name, node.id
                    )
                })?;
                let (gateway, events) =
                    yixin_scope_mod_multi_account::RemoteGateway::connect(&endpoint, &acc.name)
                        .map_err(err)?;
                tracing::info!(
                    account = %acc.name,
                    node = %endpoint.id,
                    address = %endpoint.address,
                    "账户走远程节点代理"
                );
                let gateway: Arc<dyn yixin_scope_gateway_ctp::TdGatewayApi> = gateway;
                let service = TradingService::remote(
                    live,
                    state.specs(),
                    gateway,
                    acc.name.clone(),
                    order_ref_file,
                )
                .map_err(err)?;
                (service, events)
            }
            None => {
                let auth_code = acc.effective_auth_code();
                tracing::info!(
                    account = %acc.name,
                    credential = %acc.credential_hint(),
                    "CTP 凭据已解析"
                );
                let td_config = CtpTdConfig {
                    front_addrs: acc.td_front_addrs(),
                    broker_id: acc.broker_id.clone(),
                    user_id: acc.user_id.clone(),
                    password: password.clone(),
                    app_id: acc.app_id.clone(),
                    auth_code,
                    product_info: acc.effective_product_info(),
                    investor_id: acc.investor_id.clone(),
                    flow_path: state
                        .paths
                        .flow_dir()
                        .join("td")
                        .join(&tag)
                        .to_string_lossy()
                        .into_owned(),
                    production_mode: acc.production_mode,
                    order_ref_file,
                };
                TradingService::ctp(live, state.specs(), td_config, acc.name.clone())
                    .map_err(err)?
            }
        };
    let service = service
        .with_registry(state.registry.clone())
        .with_position_store(PositionStore::new(state.paths.positions_dir()));
    // 合规日志：风控拦截/告警/连接事件按日 JSONL，目录按账户隔离（ASCII 安全名）。
    let service = service.with_compliance(
        state
            .paths
            .logs_dir()
            .join("compliance")
            .join(flow_tag(&acc.name)),
    );
    // 实例创建时校验合约可达性；白名单与 CTP 实际订阅清单同口径。
    let service = service.with_subscribed(md_instruments.clone());
    // 风控告警 webhook 外发（配置关闭时为空操作）。
    let service = service.with_notify(&state.config().notify, &acc.name);
    // 恢复上次会话持久化的策略实例（在网关启动前挂载，避免错过首个行情事件）。
    #[cfg(feature = "strategy")]
    restore_instances(&state, &service);
    let initial = service.snapshot();

    // 会话槽位独立：多账户各占一份，互不影响。
    let slot: SessionSlot = Arc::new(Mutex::new(Some(service)));
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let session = match AccountSession::attach(
        Some(account_id.clone()),
        slot,
        stop,
        state.sink.clone(),
        md_instruments.clone(),
    ) {
        Ok(session) => session,
        Err(e) => return Err(err(e)),
    };

    // 行情走共享枢纽：同组账户复用一条连接，引用计数管理订阅生命周期。
    let multi_cfg = state.multi_config();
    let md = match state.md_hub.attach(
        account_id.clone(),
        MdAttachConfig {
            fronts: acc.md_front_addrs(),
            broker_id: acc.broker_id.clone(),
            user_id: acc.user_id.clone(),
            password: password.clone(),
            flow_path: state.paths.flow_dir().join("trade_md").join(&tag),
            production_mode: acc.production_mode,
            drop_stale_ticks: acc.production_mode,
            instruments: md_instruments,
            record_market_data: acc.record_market_data,
            // 凭据捐赠：优先用配置指定的账户登录共享行情连接。
            prefer_donor: multi_cfg.md_credential_account.as_deref() == Some(acc.name.as_str()),
            // 行情跟着账户归属走：同一个节点的账户才允许复用同一条行情连接。
            node: node.as_ref().map(|n| n.id.trim().to_string()),
        },
    ) {
        Ok(md) => md,
        Err(e) => {
            session.abort();
            state.multi.remove(&account_id);
            return Err(err(e));
        }
    };
    if let Err(e) = state.multi.install(session.clone()) {
        // 极端竞态：同一账户在两次校验之间被装上。收拾干净再报错。
        state.md_hub.detach(&account_id);
        session.abort();
        return Err(err(e));
    }

    let opts = CtpSessionOptions {
        instrument: id,
        drive_period,
        synth_periods,
        legacy_synthesis,
        record_market_data: md.recorder.clone(),
        stale_quote_secs: multi_cfg.stale_quote_secs,
        stale_policy: state.stale_policy(),
        specs: state.specs(),
        calendar: state.calendar(),
        bar_store: Some(state.data().store()),
        on_stopped: {
            let hub = state.md_hub.clone();
            let account = account_id.clone();
            // 会话结束即释放行情引用：否则行情连接会一直占着 CTP 席位。
            Some(Arc::new(move || hub.detach(&account)))
        },
    };
    if let Err(e) = session.start_ctp(events, md.ticks, opts) {
        state.md_hub.detach(&account_id);
        state.multi.remove(&account_id);
        return Err(err(e));
    }
    Ok(initial)
}

/// 会话快照轮询：无会话时返回空快照而不是报错。
#[tauri::command]
pub(crate) fn trading_snapshot(
    state: State<'_, AppState>,
    account: Option<String>,
) -> TradingSnapshot {
    state.multi.snapshot(account.as_deref())
}

/// 轻量轮询：账户面板高频刷新用，不含完整持仓明细。
#[tauri::command]
pub(crate) fn trading_poll(state: State<'_, AppState>, account: Option<String>) -> TradingPoll {
    state.multi.poll(account.as_deref())
}

/// 立即对账：柜台持仓/委托与本地记录比对。
#[tauri::command]
pub(crate) fn reconcile_now(
    state: State<'_, AppState>,
    account: Option<String>,
) -> Result<ReconcileReport, String> {
    state
        .session(account.as_deref())?
        .service(|service| service.reconcile().map_err(err))
}
