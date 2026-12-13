import { lazy } from "react";
import type { ModuleDef } from "./types";

// 策略交易页：策略管理、回测、参数优化。
const StrategyPage = lazy(() => import("../pages/StrategyPage"));
const BacktestPage = lazy(() => import("../pages/BacktestPage"));
const OptimizePage = lazy(() => import("../pages/OptimizePage"));

export const strategyModule: ModuleDef = {
  key: "strategy",
  label: "策略库",
  icon: "strategy",
  group: "研究",
  module: "strategy-trading",
  preload: () => void import("../pages/StrategyPage"),
  render: (ctx) => <StrategyPage instruments={ctx.instruments} />,
};

export const backtestModule: ModuleDef = {
  key: "backtest",
  label: "回测",
  icon: "backtest",
  group: "研究",
  module: "strategy-trading",
  preload: () => void import("../pages/BacktestPage"),
  render: (ctx) => (
    <BacktestPage instruments={ctx.instruments} strategies={ctx.strategies} />
  ),
};

export const optimizeModule: ModuleDef = {
  key: "optimize",
  label: "参数优化",
  icon: "optimize",
  group: "研究",
  module: "strategy-trading",
  preload: () => void import("../pages/OptimizePage"),
  render: (ctx) => (
    <OptimizePage instruments={ctx.instruments} strategies={ctx.strategies} />
  ),
};
