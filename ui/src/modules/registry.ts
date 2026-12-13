import type { AppModule, ModuleDef, ModuleGroup } from "./types";
import {
  overviewModule,
  deskModule,
  accountModule,
  riskModule,
  dataModule,
  productModule,
  settingsModule,
} from "./base";
import { strategyModule, backtestModule, optimizeModule } from "./strategy-trading";

/**
 * 页面清单，顺序即导航顺序与 Alt 编号。
 *
 * 带 `module` 字段的页面由后端装配结果控制：壳层安装某个模块后，
 * `list_modules` 会返回其名字，这里才显示对应页面。
 */
const DEFS: ModuleDef[] = [
  overviewModule,
  deskModule,
  accountModule,
  riskModule,
  strategyModule,
  backtestModule,
  optimizeModule,
  dataModule,
  productModule,
  settingsModule,
];

function withHint(list: ModuleDef[]): AppModule[] {
  return list.map((module, index) => ({ ...module, hint: `Alt+${index + 1}` }));
}

/** 按后端已装配模块过滤；未声明 `module` 的基础页始终显示。 */
export function resolveModules(enabled: string[]): AppModule[] {
  return withHint(DEFS.filter((m) => !m.module || enabled.includes(m.module)));
}

/** 按分组归并（分组顺序由模块首次出现顺序决定）。 */
export function groupModules(
  list: AppModule[],
): { label: ModuleGroup; items: AppModule[] }[] {
  const groups: { label: ModuleGroup; items: AppModule[] }[] = [];
  for (const module of list) {
    let group = groups.find((g) => g.label === module.group);
    if (!group) {
      group = { label: module.group, items: [] };
      groups.push(group);
    }
    group.items.push(module);
  }
  return groups;
}

/** 当前页：key 已不可用（模块被卸载）时回退到第一页。 */
export function currentModule(list: AppModule[], key: string): AppModule {
  return list.find((m) => m.key === key) ?? list[0] ?? { ...overviewModule, hint: "Alt+1" };
}

export type TabKey = string;
