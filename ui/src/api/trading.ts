import { invoke } from "@tauri-apps/api/core";
import type {
  AggregateSnapshot,
  AlgoRequest,
  BatchCancelReport,
  CancelScope,
  CloseReport,
  ComplianceEntry,
  GroupCancelReport,
  GroupOrderInput,
  GroupProgress,
  GlobalFlattenReport,
  GlobalRiskLimits,
  GlobalRiskStatus,
  JournalArchive,
  LiveSnapshot,
  ManualOrder,
  MdGroupInfo,
  OrderEvent,
  PortfolioVar,
  ReconcileReport,
  SessionRequest,
  SessionSummary,
  StopReport,
  StoredPositionSnapshot,
  StrategyInstanceSpec,
  StrategyInstanceView,
  Trade,
  TradingPoll,
  TradingSnapshot,
} from "../types";

/** 实盘交易命令：会话、委托、算法单、日志、合规与对账。 */
export const tradingApi = {
  startPaper: (req: SessionRequest, intervalMs?: number) =>
    invoke<LiveSnapshot>("start_paper", { req, intervalMs: intervalMs ?? 60 }),
  startCtpTrading: (req: SessionRequest, account?: string | null) =>
    invoke<LiveSnapshot>("start_ctp_trading", { req, account: account ?? null }),
  /** 停止指定账户会话；缺省按主会话/默认账户解析（与旧界面兼容）。 */
  stopTrading: (account?: string | null) =>
    invoke<void>("stop_trading", { account: account ?? null }),
  /** 一键停止全部账户会话，返回成功/失败明细。 */
  stopAllTrading: () => invoke<StopReport>("stop_all_trading"),
  /** 已完成接入的会话清单（含未运行的已注册会话）。 */
  listSessions: () => invoke<SessionSummary[]>("list_sessions"),
  /** 共享行情分组：同一前置的账户共用一条连接。 */
  mdGroups: () => invoke<MdGroupInfo[]>("md_groups"),
  tradingSnapshot: (account?: string | null) =>
    invoke<TradingSnapshot>("trading_snapshot", { account: account ?? null }),
  tradingPoll: (account?: string | null) =>
    invoke<TradingPoll>("trading_poll", { account: account ?? null }),

  /** 策略实例管理：多实例共享会话账户，实例出错只停用自身。 */
  addInstance: (spec: StrategyInstanceSpec, account?: string | null) =>
    invoke<StrategyInstanceView>("strategy_instance_add", { spec, account: account ?? null }),
  /** 一键回放：用编辑器内容临时编译实例，不写 strategies/、不持久化配置。 */
  addInstanceSource: (spec: StrategyInstanceSpec, source: string, account?: string | null) =>
    invoke<StrategyInstanceView>("strategy_instance_add_source", {
      spec,
      source,
      account: account ?? null,
    }),
  removeInstance: (id: number, account?: string | null) =>
    invoke<void>("strategy_instance_remove", { id, account: account ?? null }),
  setInstanceEnabled: (id: number, enabled: boolean, account?: string | null) =>
    invoke<void>("strategy_instance_set_enabled", { id, enabled, account: account ?? null }),
  reloadInstance: (id: number, account?: string | null) =>
    invoke<StrategyInstanceView>("strategy_instance_reload", { id, account: account ?? null }),
  /** 修改参数：按新参数重建实例（统计清零），成功后写回持久化配置。 */
  setInstanceParams: (id: number, params: Record<string, number>, account?: string | null) =>
    invoke<StrategyInstanceView>("strategy_instance_set_params", {
      id,
      params,
      account: account ?? null,
    }),
  /** 已保存的实例配置（不依赖运行中的会话）：会话参数展示自动订阅清单用。 */
  savedInstanceSpecs: () => invoke<StrategyInstanceSpec[]>("saved_instance_specs"),
  placeOrder: (order: ManualOrder, account?: string | null) =>
    invoke<number | null>("place_order", { order, account: account ?? null }),
  /** 创建本地算法单（TWAP / POV），返回父单号。 */
  spawnAlgo: (req: AlgoRequest, account?: string | null) =>
    invoke<number>("spawn_algo", { req, account: account ?? null }),
  cancelAlgo: (algoId: number, account?: string | null) =>
    invoke<void>("cancel_algo", { algoId, account: account ?? null }),
  resumeAlgo: (algoId: number, account?: string | null) =>
    invoke<void>("resume_algo", { algoId, account: account ?? null }),
  /** 组合历史模拟 VaR / CVaR（按当前持仓与日线计算）。 */
  portfolioVar: (account?: string | null) =>
    invoke<PortfolioVar>("portfolio_var", { account: account ?? null }),
  cancelOrder: (orderId: number, account?: string | null) =>
    invoke<void>("cancel_order", { orderId, account: account ?? null }),
  /** 批量撤单：全撤 / 按合约 / 按勾选；只撤单不停开仓（停开仓用 `emergencyStop`）。 */
  cancelBatch: (scope: CancelScope, account?: string | null) =>
    invoke<BatchCancelReport>("cancel_batch", { scope, account: account ?? null }),
  /** 改价：限价单撤单重发（返回新单号）；条件单只改触发价（返回原单号）。 */
  modifyOrder: (orderId: number, instrument: string, price: number, account?: string | null) =>
    invoke<number | null>("modify_order", { orderId, instrument, price, account: account ?? null }),
  /** 急停：撤销全部活动委托 + 停止开仓，返回可展示的结果文案。 */
  emergencyStop: (reason?: string | null, account?: string | null) =>
    invoke<string>("emergency_stop", { reason: reason ?? null, account: account ?? null }),
  /** 解除人工急停；返回是否确有可解除的急停。 */
  resumeTrading: (account?: string | null) =>
    invoke<boolean>("resume_trading", { account: account ?? null }),
  closePosition: (
    instrument?: string | null,
    side?: "long" | "short" | null,
    qty?: number | null,
    offset?: "close_today" | "close_yesterday" | null,
    combo?: string | null,
    account?: string | null,
  ) =>
    invoke<CloseReport>("close_position", {
      instrument: instrument ?? null,
      side: side ?? null,
      qty: qty ?? null,
      offset: offset ?? null,
      combo: combo ?? null,
      account: account ?? null,
    }),
  setPositionStop: (
    instrument: string,
    side: "long" | "short",
    stopLossTicks: number,
    takeProfitTicks: number,
    trailingTicks: number,
    account?: string | null,
  ) =>
    invoke<void>("set_position_stop", {
      instrument,
      side,
      stopLossTicks,
      takeProfitTicks,
      trailingTicks,
      account: account ?? null,
    }),
  latestPositionSnapshot: (account: string) =>
    invoke<StoredPositionSnapshot | null>("latest_position_snapshot", { account }),
  listPositionSnapshots: (account: string, limit = 30) =>
    invoke<StoredPositionSnapshot[]>("list_position_snapshots", { account, limit }),
  /** 交易归档索引：有委托事件或成交的账户与交易日（会话未运行也可查）。 */
  journalIndex: () => invoke<JournalArchive[]>("journal_index"),
  /** 某账户某交易日的委托事件（观测时间正序，最多 limit 条）。 */
  orderJournal: (account: string, day: string, limit = 500) =>
    invoke<OrderEvent[]>("order_journal", { account, day, limit }),
  /** 某账户某交易日的成交明细（成交时间正序，最多 limit 条）。 */
  tradeJournal: (account: string, day: string, limit = 500) =>
    invoke<Trade[]>("trade_journal", { account, day, limit }),
  /** 导出某账户某交易日的成交明细 CSV 到 output/，返回文件路径。 */
  tradeJournalExport: (account: string, day: string) =>
    invoke<string>("trade_journal_export", { account, day }),
  /** 导出某账户某交易日的委托事件 CSV 到 output/，返回文件路径。 */
  orderJournalExport: (account: string, day: string) =>
    invoke<string>("order_journal_export", { account, day }),
  /** 合规日志索引：有记录的账户与交易日（会话未运行也可查）。 */
  complianceIndex: () => invoke<JournalArchive[]>("compliance_index"),
  /** 某账户某交易日的合规记录（风控拦截/告警/柜台错误/连接事件）。 */
  complianceDay: (account: string, day: string, limit = 500) =>
    invoke<ComplianceEntry[]>("compliance_day", { account, day, limit }),
  /** 导出合规日志 CSV 到 output/，返回文件路径（报送附件用）。 */
  complianceExport: (account: string, day: string) =>
    invoke<string>("compliance_export", { account, day }),
  reconcileNow: (account?: string | null) =>
    invoke<ReconcileReport>("reconcile_now", { account: account ?? null }),

  /** 群组下单：按分配策略把一笔父单拆到多账户，返回父单进度。 */
  placeGroupOrder: (req: GroupOrderInput) => invoke<GroupProgress>("place_group_order", { req }),
  /** 单个父单最新进度；标签不存在时返回 null。 */
  groupProgress: (groupTag: string) =>
    invoke<GroupProgress | null>("group_progress", { groupTag }),
  /** 全部父单进度（按标签升序），群组页轮询用。 */
  groupOrders: () => invoke<GroupProgress[]>("group_orders"),
  /** 整组撤单：只撤活动子单，终态子单跳过。 */
  cancelGroup: (groupTag: string) =>
    invoke<GroupCancelReport>("cancel_group", { groupTag }),
  /** 全账户聚合视图：总权益、可用、保证金占用率与净持仓。 */
  aggregateSnapshot: () => invoke<AggregateSnapshot>("aggregate_snapshot"),

  /** 全局风控状态：阈值、暴露、最近一秒报单数与拦截记录。 */
  globalRiskStatus: () => invoke<GlobalRiskStatus>("global_risk_status"),
  /** 运行时调整全局阈值：只影响后续请求。 */
  setGlobalRiskLimits: (limits: GlobalRiskLimits) =>
    invoke<GlobalRiskStatus>("set_global_risk_limits", { limits }),
  /** 清除全局拦截记录（组预算累计不动）。 */
  clearGlobalRiskTrips: () => invoke<GlobalRiskStatus>("clear_global_risk_trips"),
  /** 全局紧急全平：二次确认由调用方完成，这里显式传 confirm。 */
  globalFlattenAll: () => invoke<GlobalFlattenReport>("global_flatten_all", { confirm: true }),
};
