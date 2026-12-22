import test from "node:test";
import assert from "node:assert/strict";
import { resolveModuleDefs } from "../src/shared/registry.ts";
import { instrumentLabel } from "../src/shared/format.ts";
import { splitInstrument } from "../src/shared/watchlist.ts";

const noop = () => null;
const defs = [
  { key: "desk", label: "交易", icon: "layers", group: "交易", preload: noop, render: noop },
  { key: "data", label: "数据", icon: "data", group: "数据", preload: noop, render: noop },
];

test("共享注册表生成 Alt 快捷键", () => {
  assert.deepEqual(
    resolveModuleDefs(defs, []).map((m) => `${m.key}:${m.hint}`),
    ["desk:Alt+1", "data:Alt+2"],
  );
});

test("共享格式化与合约解析", () => {
  assert.equal(instrumentLabel("螺纹钢", "SHFE.rb2601"), "螺纹钢（SHFE.rb2601）");
  assert.deepEqual(splitInstrument("SHFE.rb2601"), { exchange: "SHFE", code: "rb2601" });
});
