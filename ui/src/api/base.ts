import { invoke } from "@tauri-apps/api/core";
import type {
  AccountInfo,
  AppConfig,
  AppInfo,
  ClearReport,
  ContractRow,
  DataResponse,
  DatasetDetail,
  DatasetReadiness,
  DeleteReport,
  ExportReport,
  InstrumentSpec,
  MarketQuote,
  MarketView,
  OptionGreeks,
  ProductView,
  QualityReport,
  RuntimeMetrics,
  SinaUpdate,
  StoreQualityReport,
  SystemHealth,
  TickDayInfo,
} from "../types";

/** 基础模块命令：信息、配置、品种、数据、行情与行情网关。 */
export const baseApi = {
  appInfo: () => invoke<AppInfo>("app_info"),
  /** 后端已装配的模块名：前端据此决定显示哪些页面。 */
  listModules: () => invoke<string[]>("list_modules"),
  listInstruments: () => invoke<InstrumentSpec[]>("list_instruments"),
  instrumentSpec: (instrument: string) =>
    invoke<InstrumentSpec | null>("instrument_spec", { instrument }),
  optionGreeks: (args: {
    instrument: string;
    forward: number;
    volatility?: number | null;
    riskFreeRate?: number | null;
    marketPrice?: number | null;
    asOf?: string | null;
  }) =>
    invoke<OptionGreeks>("option_greeks", {
      instrument: args.instrument,
      forward: args.forward,
      volatility: args.volatility ?? null,
      riskFreeRate: args.riskFreeRate ?? null,
      marketPrice: args.marketPrice ?? null,
      asOf: args.asOf ?? null,
    }),
  listProducts: () => invoke<ProductView[]>("list_products"),
  saveProduct: (product: ProductView) =>
    invoke<ProductView[]>("save_product", { product }),

  loadConfig: () => invoke<AppConfig>("load_config"),
  saveConfig: (config: AppConfig) => invoke<void>("save_config", { config }),

  /** 当前数据修订号：与 onDataChanged 事件一起做增量刷新。 */
  dataRevision: () => invoke<number>("data_revision"),
  /** 数据集就绪度预检：与回测/模拟盘门禁同一口径。 */
  datasetReadiness: (instrument: string, period: string, from?: string | null, to?: string | null) =>
    invoke<DatasetReadiness>("dataset_readiness", {
      instrument,
      period,
      from: from && from.length > 0 ? from : null,
      to: to && to.length > 0 ? to : null,
    }),
  listDatasetInfos: () => invoke<DatasetDetail[]>("list_dataset_infos"),
  /** 整库巡检：逐个数据集跑质量校验，单个损坏不中断。 */
  validateStoreAll: (limit?: number | null) =>
    invoke<StoreQualityReport>("validate_store_all", { limit: limit ?? null }),
  /** 系统自检：配置/日历/数据目录/磁盘/CTP/网关/行情新鲜度。 */
  systemHealth: () => invoke<SystemHealth>("system_health"),
  /** 运行指标：引擎事件、行情 tick、处理积压与写盘耗时。 */
  runtimeMetrics: () => invoke<RuntimeMetrics>("runtime_metrics"),
  /** 实时 tick 落盘概览：一个交易日、一个合约一行。 */
  tickOverview: () => invoke<TickDayInfo[]>("tick_overview"),
  deleteDataset: (instrument: string, period: string) =>
    invoke<DeleteReport>("delete_dataset", { instrument, period }),
  /** `dryRun` 为 true 时只返回影响统计，不真正删除。 */
  deleteDatasetRange: (
    instrument: string,
    period: string,
    from?: string | null,
    to?: string | null,
    dryRun = false,
  ) =>
    invoke<DeleteReport>("delete_dataset_range", {
      instrument,
      period,
      from: from && from.length > 0 ? from : null,
      to: to && to.length > 0 ? to : null,
      dryRun,
    }),
  /** 清空行情数据库（K 线 / tick）：`dryRun` 只汇总影响，不删除。 */
  clearAllData: (scope: "all" | "bars" | "ticks" = "all", dryRun = false) =>
    invoke<ClearReport>("clear_all_data", { scope, dryRun }),
  /** 导出数据集为 CSV / Parquet；区间两端可省。 */
  exportDataset: (
    instrument: string,
    period: string,
    format: "csv" | "parquet",
    from?: string | null,
    to?: string | null,
  ) =>
    invoke<ExportReport>("export_dataset", {
      instrument,
      period,
      format,
      from: from && from.length > 0 ? from : null,
      to: to && to.length > 0 ? to : null,
    }),
  generateMock: (instrument: string, period: string, bars: number, start?: string, seed?: number) =>
    invoke<DataResponse>("generate_mock", {
      instrument,
      period,
      bars,
      start: start && start.length > 0 ? start : null,
      seed: seed ?? 42,
    }),
  importCsv: (instrument: string, period: string, path: string) =>
    invoke<DataResponse>("import_csv", { instrument, period, path }),
  /** 在线导入历史行情：新浪（日线全历史/分钟近几日）与东财（分钟近期补缺）。 */
  importHistory: (
    instrument: string,
    period: string,
    source: string,
    start?: string | null,
    end?: string | null,
  ) =>
    invoke<DataResponse>("import_history", {
      instrument,
      period,
      source,
      start: start && start.length > 0 ? start : null,
      end: end && end.length > 0 ? end : null,
    }),
  /** 用新浪行情把已有 1m/1d 数据集补齐到最新。 */
  updateFromSina: (instrument: string, period: string) =>
    invoke<SinaUpdate>("update_from_sina", { instrument, period }),
  /** 东财合约清单，可按品种代码前缀过滤。 */
  listContracts: (exchange: string, product: string) =>
    invoke<ContractRow[]>("list_contracts", { exchange, product }),
  checkQuality: (instrument: string, period: string) =>
    invoke<QualityReport>("check_quality", { instrument, period }),

  marketOverview: () => invoke<MarketQuote[]>("market_overview"),
  getMarket: (instrument: string, period: string, limit = 180) =>
    invoke<MarketView>("get_market", { instrument, period, limit }),
  normalizeInstrument: (instrument: string) =>
    invoke<string>("normalize_instrument", { instrument }),

  mdStart: (instrument: string, account?: string) =>
    invoke<void>("md_start", { instrument, account: account ?? null }),
  mdStop: () => invoke<void>("md_stop"),
  mdSubscribe: (instrument: string, account?: string) =>
    invoke<void>("md_subscribe", { instrument, account: account ?? null }),
  mdUnsubscribe: (instrument: string) =>
    invoke<void>("md_unsubscribe", { instrument }),
  listAccounts: () => invoke<AccountInfo[]>("list_accounts"),
};
