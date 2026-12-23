import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync, existsSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

/**
 * 样式守卫：共享 base.css 抽取曾因按行删减选择器列表留下悬空逗号（`button, input, select,`），
 * 使后续规则被套用到表单控件上，界面比例与配色整体错乱，而构建不会报错（CSS 解析器静默丢弃非法规则）。
 * 这里在产品侧兜底：选择器列表必须完整、共享样式必须被引入、共享样式引用的变量必须有定义。
 */
const here = dirname(fileURLToPath(import.meta.url));
const srcDir = join(here, "..", "src");
const stylesPath = join(srcDir, "styles.css");
const basePath = join(srcDir, "shared", "styles", "base.css");

/** 运行期由 JS 写入的自定义属性（不在 CSS 中声明）。 */
const RUNTIME_VARS = ["--desk-ticket-h", "--desk-bottom-h", "--dpi-scale", "--ui-zoom"];

function read(file: string): string {
  assert.ok(existsSync(file), `缺少样式文件 ${file}`);
  return readFileSync(file, "utf8");
}

/** 去掉注释后的样式文本。 */
function stripComments(css: string): string {
  return css.replace(/\/\*[\s\S]*?\*\//g, "");
}

/** 取出所有规则前导（选择器列表或 at-rule 前导）。 */
function preludes(css: string): string[] {
  const out: string[] = [];
  for (const m of stripComments(css).matchAll(/([^{};]+)\{/g)) {
    const p = m[1].trim();
    if (p.length > 0) out.push(p);
  }
  return out;
}

test("styles.css 引入共享基础样式", () => {
  const css = read(stylesPath);
  assert.match(
    css,
    /@import\s+"\.\/shared\/styles\/base\.css";/,
    "styles.css 必须以 @import \"./shared/styles/base.css\"; 引入共享样式",
  );
  const before = css.slice(0, css.indexOf("@import"));
  assert.equal(stripComments(before).trim(), "", "@import 之前只允许出现注释");
});

test("样式文件不含残缺的选择器列表", () => {
  for (const file of [stylesPath, basePath]) {
    const css = read(file);
    for (const p of preludes(css)) {
      if (p.startsWith("@")) continue;
      assert.ok(!p.endsWith(","), `${file}: 选择器列表以逗号结尾（规则被截断）：${p.slice(-80)}`);
      const parts = p.split(",").map((s) => s.trim());
      for (const part of parts) {
        assert.ok(part.length > 0, `${file}: 选择器列表含空片段：${p.slice(-80)}`);
      }
    }
    assert.ok(
      !/,\s*\{/.test(stripComments(css)),
      `${file}: 存在 ", {" 形式的非法选择器列表`,
    );
  }
});

test("共享样式引用的自定义属性在本产品有定义", () => {
  const baseCss = read(basePath);
  const used = new Set<string>();
  // 只统计无 fallback 的 var(--x)：带 fallback 时缺失不影响渲染
  for (const m of baseCss.matchAll(/var\(\s*(--[a-z0-9-]+)\s*\)/g)) used.add(m[1]);
  const defined = new Set<string>(RUNTIME_VARS);
  for (const css of [baseCss, read(stylesPath)]) {
    for (const m of css.matchAll(/(--[a-z0-9-]+)\s*:/g)) defined.add(m[1]);
  }
  const missing = [...used].filter((v) => !defined.has(v));
  assert.deepEqual(missing, [], `base.css 引用了本产品未定义的自定义属性：${missing.join(", ")}`);
});
