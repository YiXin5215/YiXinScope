import { invoke } from "@tauri-apps/api/core";
import type {
  BacktestRequest,
  BacktestResult,
  OptimizeRequest,
  OptimizeResponse,
  ScriptParamSpec,
  StrategyInfo,
  TemplateApplyInput,
  TemplateApplyReport,
} from "../types";

/** 策略交易模块命令：策略管理与回测/优化。 */
export const strategyApi = {
  listStrategies: () => invoke<StrategyInfo[]>("list_strategies"),
  readStrategy: (name: string) => invoke<string>("read_strategy", { name }),
  saveStrategy: (name: string, source: string) => invoke<void>("save_strategy", { name, source }),
  /** 脚本顶层 `params` 的声明（名称/类型/默认值）：参数表单据此决定控件类型。 */
  strategyParamSchema: (name: string) =>
    invoke<ScriptParamSpec[]>("strategy_param_schema", { name }),

  runBacktest: (req: BacktestRequest) => invoke<BacktestResult>("run_backtest", { req }),
  /** 一键回测：直接用编辑器内容编译运行，不写 strategies/。 */
  runBacktestSource: (req: BacktestRequest, source: string) =>
    invoke<BacktestResult>("run_backtest_source", { req, source }),
  /** 请求中止正在运行的回测，引擎在下一个进度点返回取消错误。 */
  cancelBacktest: () => invoke<void>("cancel_backtest"),
  runOptimize: (req: OptimizeRequest) => invoke<OptimizeResponse>("run_optimize", { req }),
  exportReport: (req: BacktestRequest, path?: string | null) =>
    invoke<string>("export_report", { req, path: path && path.length > 0 ? path : null }),
  /** M1 策略模板：同一份参数套用到多个账户，可选按可用资金缩放手数。 */
  applyStrategyTemplate: (input: TemplateApplyInput) =>
    invoke<TemplateApplyReport>("strategy_template_apply", { input }),
};
