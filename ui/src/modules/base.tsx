import { lazy } from "react";
import type { ModuleDef } from "./types";

// 基础页：总览、交易执行、账户矩阵、组合风控、数据、品种、设置。
const OverviewPage = lazy(() => import("../pages/OverviewPage"));
const DeskPage = lazy(() => import("../pages/DeskPage"));
const AccountPage = lazy(() => import("../pages/AccountPage"));
const RiskPage = lazy(() => import("../pages/RiskPage"));
const DataPage = lazy(() => import("../pages/DataPage"));
const ProductPage = lazy(() => import("../pages/ProductPage"));
const SettingsPage = lazy(() => import("../pages/SettingsPage"));

export const overviewModule: ModuleDef = {
  key: "overview",
  label: "总览",
  icon: "market",
  group: "交易台",
  preload: () => void import("../pages/OverviewPage"),
  render: (ctx) => <OverviewPage onNavigate={ctx.onNavigate} />,
};

export const deskModule: ModuleDef = {
  key: "desk",
  label: "交易执行",
  icon: "layers",
  group: "交易台",
  preload: () => void import("../pages/DeskPage"),
  render: (ctx) => (
    <DeskPage
      source={ctx.source}
      onPickSource={ctx.onPickSource}
      instruments={ctx.instruments}
      strategies={ctx.strategies}
    />
  ),
};

export const accountModule: ModuleDef = {
  key: "account",
  label: "账户矩阵",
  icon: "trading",
  group: "交易台",
  preload: () => void import("../pages/AccountPage"),
  render: (ctx) => (
    <AccountPage
      source={ctx.source}
      onPickSource={ctx.onPickSource}
      instruments={ctx.instruments}
    />
  ),
};

export const riskModule: ModuleDef = {
  key: "risk",
  label: "组合风控",
  icon: "shield",
  group: "交易台",
  preload: () => void import("../pages/RiskPage"),
  render: (ctx) => (
    <RiskPage source={ctx.source} instruments={ctx.instruments} />
  ),
};

export const dataModule: ModuleDef = {
  key: "data",
  label: "数据中心",
  icon: "data",
  group: "数据",
  preload: () => void import("../pages/DataPage"),
  render: (ctx) => <DataPage instruments={ctx.instruments} title="数据中心" />,
};

export const productModule: ModuleDef = {
  key: "product",
  label: "品种规格",
  icon: "product",
  group: "数据",
  preload: () => void import("../pages/ProductPage"),
  render: () => <ProductPage />,
};

export const settingsModule: ModuleDef = {
  key: "settings",
  label: "系统设置",
  icon: "settings",
  group: "系统",
  preload: () => void import("../pages/SettingsPage"),
  render: () => <SettingsPage />,
};
