// 渲染冒烟门禁的产品侧入口：找到 YiXinShared 的 render-smoke.mjs，用本产品的构建产物与快照调用它。
// 共享 UI 脚本不随 src/ 同步到产品仓库，因此这里按 sync-shared.mjs 相同的候选顺序定位。
//
//   npm run render-check     比对 tests/render-snapshot.json（CI 用）
//   npm run render-update    重新生成快照（确认改动是有意的之后提交）
import { existsSync } from "node:fs";
import path from "node:path";
import { spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
const uiDir = path.resolve(here, "..");

// 本产品的 vite 入口页（rollupOptions.input）。
const ENTRY = "index.html";

const candidates = [
  process.env.YIXIN_SHARED_UI && path.resolve(process.env.YIXIN_SHARED_UI, "..", "scripts", "render-smoke.mjs"),
  path.resolve(uiDir, "../../YiXinShared/ui/scripts/render-smoke.mjs"),
  path.resolve(uiDir, "../.shared/ui/scripts/render-smoke.mjs"),
].filter(Boolean);

const script = candidates.find((file) => existsSync(file));
if (!script) {
  console.error(
    `未找到共享渲染门禁脚本，请检出 YiXinShared 到同级目录，或设置 YIXIN_SHARED_UI。已尝试：\n${candidates.join("\n")}`,
  );
  process.exit(1);
}

const args = [
  script,
  "--dist", path.join(uiDir, "dist"),
  "--entry", ENTRY,
  "--snapshot", path.join(uiDir, "tests", "render-snapshot.json"),
  ...process.argv.slice(2),
];

const result = spawnSync(process.execPath, args, { stdio: "inherit" });
process.exit(result.status ?? 1);
