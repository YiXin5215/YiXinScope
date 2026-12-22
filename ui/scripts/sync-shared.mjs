import {
  existsSync,
  mkdirSync,
  readFileSync,
  readdirSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
const uiDir = path.resolve(here, "..");

const candidates = [
  process.env.YIXIN_SHARED_UI,
  path.resolve(uiDir, "../../YiXinShared/ui/src"),
  path.resolve(uiDir, "../.shared/ui/src"),
].filter(Boolean);

const srcRoot = candidates.find((dir) => existsSync(path.join(dir, "registry.ts")));
if (!srcRoot) {
  console.error(
    `未找到共享 UI 源码，请检出 YiXinShared 到同级目录，或设置 YIXIN_SHARED_UI。已尝试：\n${candidates.join("\n")}`,
  );
  process.exit(1);
}

const destRoot = path.join(uiDir, "src", "shared");
const typesEntry = path.join(uiDir, "src", "types", "index.ts");

function copyShared(srcDir, destDir) {
  for (const name of readdirSync(srcDir)) {
    const src = path.join(srcDir, name);
    const dest = path.join(destDir, name);
    if (statSync(src).isDirectory()) {
      copyShared(src, dest);
      continue;
    }
    if (!/\.(tsx?|css)$/.test(name)) continue;
    mkdirSync(path.dirname(dest), { recursive: true });
    let text = readFileSync(src, "utf8");
    let rel = path.relative(path.dirname(dest), typesEntry).replaceAll("\\", "/");
    rel = rel.replace(/\.ts$/, "");
    if (!rel.startsWith(".")) rel = `./${rel}`;
    text = text.replaceAll("@yixin/ui-types", rel);
    writeFileSync(dest, text);
  }
}

rmSync(destRoot, { recursive: true, force: true });
copyShared(srcRoot, destRoot);
console.log(`[shared-ui] ${srcRoot} -> ${destRoot}`);
