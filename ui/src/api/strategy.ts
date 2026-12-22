import { invoke } from "@tauri-apps/api/core";
import type {
  BacktestRequest,
  BacktestResult,
  TemplateApplyInput,
  TemplateApplyReport,
} from "../types";
import { strategyApi as sharedStrategyApi } from "../shared/api/strategy";

/** 策略交易命令：公共命令来自共享层，这里保留多账户模板等额外命令。 */
export const strategyApi = {
  ...sharedStrategyApi,
  /** 一键回测：直接用编辑器内容编译运行，不写 strategies/。 */
  runBacktestSource: (req: BacktestRequest, source: string) =>
    invoke<BacktestResult>("run_backtest_source", { req, source }),
  /** M1 策略模板：同一份参数套用到多个账户，可选按可用资金缩放手数。 */
  applyStrategyTemplate: (input: TemplateApplyInput) =>
    invoke<TemplateApplyReport>("strategy_template_apply", { input }),
};
