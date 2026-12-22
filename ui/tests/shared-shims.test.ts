import test from "node:test";
import assert from "node:assert/strict";
import { existsSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

// 与 ui/src/shared 同名的产品根文件必须是转发 shared 的 shim 或薄包装，
// 防止共享实现被本地副本悄悄覆盖而脱离 Shared 权威源。
const SRC = join(dirname(fileURLToPath(import.meta.url)), "..", "src");

const PURE_SHIMS = [
  "BacktestForm.tsx",
  "format.ts",
  "icons.tsx",
  "instrumentNames.tsx",
  "ui.tsx",
  "uiZoom.ts",
  "watchlist.ts",
];
const WRAPPERS = ["indicators.ts", "theme.ts"];

test("产品根目录同名文件保持转发共享实现", () => {
  for (const name of PURE_SHIMS) {
    const path = join(SRC, name);
    if (!existsSync(path)) continue;
    assert.match(
      readFileSync(path, "utf8"),
      /^\s*export\s+\*\s+from\s+["']\.\/shared\//,
      `ui/src/${name} 应为 re-export ./shared 的一行 shim`,
    );
  }
  for (const name of WRAPPERS) {
    const path = join(SRC, name);
    if (!existsSync(path)) continue;
    assert.match(
      readFileSync(path, "utf8"),
      /from\s+["']\.\/shared\//,
      `ui/src/${name} 应引用 ./shared 实现，而不是本地独立实现`,
    );
  }
});
