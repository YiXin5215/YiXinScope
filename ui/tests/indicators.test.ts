/**
 * 指标库单元测试：使用 node:test 直接运行 TypeScript（Node ≥ 22.6 内置类型剥离）。
 * 运行方式：在 ui 目录执行 npm test。
 */
import test from "node:test";
import assert from "node:assert/strict";
import {
  INDICATOR_SETTINGS_KEY,
  atr,
  bollinger,
  cloneIndicatorParams,
  donchian,
  ema,
  highest,
  kdj,
  loadIndicatorSettings,
  lowest,
  macd,
  normalizePeriod,
  rsi,
  sanitizeIndicatorSettings,
  saveIndicatorSettings,
  sma,
  supportResistance,
  trueRange,
  type OHLC,
} from "../src/indicators.ts";

const EPS = 1e-9;

function approx(actual: number | null, expected: number, message?: string): void {
  assert.notEqual(actual, null, message ?? `期望 ${expected}，实际为 null`);
  assert.ok(
    Math.abs((actual as number) - expected) <= EPS,
    message ?? `期望 ${expected}，实际 ${actual}`,
  );
}

function makeBars(rows: Array<[number, number, number, number]>): OHLC[] {
  return rows.map(([open, high, low, close], i) => ({
    open,
    high,
    low,
    close,
    volume: 100 + i,
  }));
}

test("normalizePeriod 处理非法与小数周期", () => {
  assert.equal(normalizePeriod(0), 0);
  assert.equal(normalizePeriod(-3), 0);
  assert.equal(normalizePeriod(Number.NaN), 0);
  assert.equal(normalizePeriod(Number.POSITIVE_INFINITY), 0);
  assert.equal(normalizePeriod(2.9), 2);
  assert.equal(normalizePeriod(5), 5);
});

test("sma 计算窗口均值并对预热期返回 null", () => {
  assert.deepEqual(sma([1, 2, 3, 4, 5], 3), [null, null, 2, 3, 4]);
  assert.deepEqual(sma([1, 2, 3], 1), [1, 2, 3]);
  assert.deepEqual(sma([], 3), []);
  assert.deepEqual(sma([1, 2, 3], 0), [null, null, null]);
  assert.deepEqual(sma([1, 2, 3], 3.8), [null, null, 2]);
});

test("sma 窗口内出现缺失值时整段返回 null", () => {
  assert.deepEqual(sma([1, Number.NaN, 3], 2), [null, null, null]);
  assert.deepEqual(sma([null, 2, 4], 2), [null, null, 3]);
  assert.deepEqual(sma([null, 2, 4], 1), [null, 2, 4]);
});

test("ema 以首个有效值为种子并按 alpha=2/(n+1) 递推", () => {
  const out = ema([1, 2, 3], 2);
  approx(out[0], 1);
  approx(out[1], 1 + (2 / 3) * (2 - 1));
  approx(out[2], 1.6666666666666665 + (2 / 3) * (3 - 1.6666666666666665));
  assert.deepEqual(ema([5, 5, 5, 5], 3), [5, 5, 5, 5]);
  assert.deepEqual(ema([], 3), []);
  assert.deepEqual(ema([1, 2], 0), [null, null]);
});

test("ema 遇到缺失值保持平滑状态不变且该点输出 null", () => {
  const out = ema([1, null, 3], 2);
  assert.equal(out[0], 1);
  assert.equal(out[1], null);
  approx(out[2], (2 / 3) * 3 + (1 / 3) * 1);
});

test("highest/lowest 滚动极值", () => {
  assert.deepEqual(highest([1, 3, 2, 5], 2), [null, 3, 3, 5]);
  assert.deepEqual(lowest([1, 3, 2, 5], 2), [null, 1, 2, 2]);
  assert.deepEqual(highest([1, 2], 0), [null, null]);
});

test("bollinger 常量序列上下轨与中轨重合", () => {
  const { mid, upper, lower } = bollinger([10, 10, 10], 3, 2);
  assert.equal(mid[2], 10);
  assert.equal(upper[2], 10);
  assert.equal(lower[2], 10);
});

test("bollinger 使用总体标准差", () => {
  const { mid, upper, lower } = bollinger([1, 2, 3], 2, 2);
  approx(mid[1], 1.5);
  approx(upper[1], 2.5);
  approx(lower[1], 0.5);
  approx(mid[2], 2.5);
  approx(upper[2], 3.5);
  approx(lower[2], 1.5);
  assert.equal(upper[0], null);
});

test("donchian 通道取窗口内最高/最低与中值", () => {
  const { upper, mid, lower } = donchian([1, 3, 2], [0, 1, 0], 2);
  assert.deepEqual(upper, [null, 3, 3]);
  assert.deepEqual(lower, [null, 0, 0]);
  assert.deepEqual(mid, [null, 1.5, 1.5]);
});

test("trueRange 首根取高低差，后续考虑跳空", () => {
  const bars = makeBars([
    [10, 10, 9, 9.5],
    [12, 13, 12, 12],
  ]);
  assert.deepEqual(trueRange(bars), [1, 3.5]);
});

test("atr 首个值取前 N 个真实波幅的均值", () => {
  const flat = makeBars([
    [10, 11, 9, 10],
    [10, 11, 9, 10],
    [10, 11, 9, 10],
  ]);
  const out = atr(flat, 3);
  assert.equal(out[0], null);
  assert.equal(out[1], null);
  approx(out[2], 2);

  const gap = makeBars([
    [10, 10, 9, 9.5],
    [12, 13, 12, 12],
    [12, 13, 12, 12],
  ]);
  const atr2 = atr(gap, 2);
  approx(atr2[1], 2.25);
  approx(atr2[2], (2.25 + 1) / 2);
});

test("atr 数据不足或周期非法时全部为 null", () => {
  const bars = makeBars([
    [1, 2, 1, 2],
    [2, 3, 2, 3],
  ]);
  assert.deepEqual(atr(bars, 3), [null, null]);
  assert.deepEqual(atr(bars, 0), [null, null]);
  assert.deepEqual(atr([], 2), []);
});

test("rsi 单调上涨为 100、单边下跌为 0、横盘为 50", () => {
  assert.deepEqual(rsi([1, 2, 3, 4, 5], 2), [null, null, 100, 100, 100]);
  assert.deepEqual(rsi([5, 4, 3, 2, 1], 2), [null, null, 0, 0, 0]);
  assert.deepEqual(rsi([3, 3, 3, 3], 2), [null, null, 50, 50]);
});

test("rsi Wilder 平滑结果与手算一致", () => {
  const out = rsi([1, 2, 3, 2, 4], 2);
  assert.equal(out[0], null);
  assert.equal(out[1], null);
  approx(out[2], 100);
  approx(out[3], 50);
  approx(out[4], 83.33333333333334);
});

test("rsi 数据不足或周期非法时全部为 null", () => {
  assert.deepEqual(rsi([1, 2, 3], 3), [null, null, null]);
  assert.deepEqual(rsi([1, 2, 3], 0), [null, null, null]);
  assert.deepEqual(rsi([], 14), []);
});

test("macd 常量序列的 DIF/DEA/柱均为 0", () => {
  const { dif, dea, hist } = macd([10, 10, 10, 10, 10], 2, 3, 2);
  for (let i = 0; i < 5; i += 1) {
    approx(dif[i], 0);
    approx(dea[i], 0);
    approx(hist[i], 0);
  }
});

test("macd 柱值等于 (DIF-DEA)×2 且上涨段 DIF 为正", () => {
  const closes = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10];
  const { dif, dea, hist } = macd(closes, 3, 5, 3);
  for (let i = 0; i < closes.length; i += 1) {
    approx(hist[i], ((dif[i] as number) - (dea[i] as number)) * 2);
  }
  assert.ok((dif[9] as number) > 0);
});

test("kdj 横盘时 K/D/J 稳定在 50", () => {
  const bars = makeBars([
    [10, 11, 9, 10],
    [10, 11, 9, 10],
    [10, 11, 9, 10],
    [10, 11, 9, 10],
  ]);
  const { k, d, j } = kdj(bars, 3, 3, 3);
  assert.equal(k[1], null);
  for (let i = 2; i < 4; i += 1) {
    approx(k[i], 50);
    approx(d[i], 50);
    approx(j[i], 50);
  }
});

test("kdj 上涨段首个 RSV 与平滑值与手算一致", () => {
  const rows: Array<[number, number, number, number]> = [];
  for (let c = 1; c <= 12; c += 1) rows.push([c, c + 1, c - 1, c]);
  const bars = makeBars(rows);
  const { k, d, j } = kdj(bars, 3, 3, 3);
  // i=2：HHV=4，LLV=0，RSV=(3-0)/4×100=75
  // K=(2×50+75)/3，D=(2×50+K)/3，J=3K-2D
  const expectedK = (2 * 50 + 75) / 3;
  const expectedD = (2 * 50 + expectedK) / 3;
  approx(k[2], expectedK);
  approx(d[2], expectedD);
  approx(j[2], 3 * expectedK - 2 * expectedD);
  // i=3：HHV=5，LLV=1，RSV=(4-1)/4×100=75
  approx(k[3], (2 * expectedK + 75) / 3);
});

test("kdj 零振幅时 RSV 回退为 50", () => {
  const bars = makeBars([
    [10, 10, 10, 10],
    [10, 10, 10, 10],
    [10, 10, 10, 10],
  ]);
  const { k, d, j } = kdj(bars, 2, 3, 3);
  approx(k[1], 50);
  approx(d[1], 50);
  approx(j[1], 50);
});

test("supportResistance 识别分形高点与低点", () => {
  const bars = makeBars([
    [5.5, 6, 5, 5.5],
    [5.8, 6.5, 5.5, 6],
    [6.2, 7, 6, 6.5],
    [6.8, 10, 6.5, 7],
    [7, 8, 6, 7],
    [6.5, 7, 5, 6],
    [5.5, 6.5, 4, 5],
    [4.2, 6, 3.5, 4.5],
    [4.2, 5, 4, 4],
  ]);
  const levels = supportResistance(bars, { lookback: 20, pivot: 1, tolerancePct: 0.001, maxLevels: 5 });
  const resistance = levels.find((l) => l.kind === "resistance");
  const support = levels.find((l) => l.kind === "support");
  assert.ok(resistance, "应识别出阻力位");
  assert.ok(support, "应识别出支撑位");
  approx(resistance!.price, 10);
  approx(support!.price, 3.5);
});

test("supportResistance 对相近价位聚类并限制返回数量", () => {
  const bars = makeBars([
    [5, 6, 4, 5],
    [5, 10, 4, 5],
    [5, 6, 4, 5],
    [5, 10.02, 4, 5],
    [5, 6, 4, 5],
    [5, 9, 4, 5],
  ]);
  const levels = supportResistance(bars, { lookback: 20, pivot: 1, tolerancePct: 0.01, maxLevels: 2 });
  assert.ok(levels.length <= 2);
  assert.ok(levels.every((l) => Number.isFinite(l.price) && l.touches >= 1));
});

test("supportResistance 空数据或非法价格时返回空数组", () => {
  assert.deepEqual(supportResistance([]), []);
  const bad = makeBars([[1, 2, 1, 2]]);
  bad[0].close = Number.NaN;
  assert.deepEqual(supportResistance(bad, { lookback: 1 }), []);
});

/** 基于 Map 的 Storage 桩，避免测试依赖浏览器环境。 */
function fakeStorage(): Storage {
  const map = new Map<string, string>();
  return {
    get length() {
      return map.size;
    },
    clear: () => map.clear(),
    getItem: (k: string) => (map.has(k) ? (map.get(k) as string) : null),
    key: () => null,
    removeItem: (k: string) => void map.delete(k),
    setItem: (k: string, v: string) => void map.set(k, v),
  };
}

test("指标设置保存后可完整读回", () => {
  const storage = fakeStorage();
  const state = {
    params: cloneIndicatorParams(),
    overlays: { ma: false, ema: true, boll: true, channel: false, sr: true },
    showVolume: false,
    indicator: "macd" as const,
  };
  state.params.ma = [3, 10, 30];
  state.params.macd = { fast: 8, slow: 21, signal: 5 };
  saveIndicatorSettings(state, storage);

  const loaded = loadIndicatorSettings(storage);
  assert.deepEqual(loaded.params.ma, [3, 10, 30]);
  assert.deepEqual(loaded.params.macd, { fast: 8, slow: 21, signal: 5 });
  assert.deepEqual(loaded.overlays, state.overlays);
  assert.equal(loaded.showVolume, false);
  assert.equal(loaded.indicator, "macd");
});

test("损坏的 JSON 回退默认设置", () => {
  const storage = fakeStorage();
  storage.setItem(INDICATOR_SETTINGS_KEY, "{not valid json");
  const loaded = loadIndicatorSettings(storage);
  assert.deepEqual(loaded.params.ma, [5, 20, 60]);
  assert.deepEqual(loaded.overlays, { ma: true, ema: false, boll: false, channel: false, sr: false });
  assert.equal(loaded.showVolume, true);
  assert.equal(loaded.indicator, "none");
});

test("非法字段被夹取或回退默认，不影响其余字段", () => {
  const s = sanitizeIndicatorSettings({
    params: {
      ma: [-5, 0, 2.9],
      ema: [12, "x"],
      boll: { period: "bad", mult: -5 },
      sr: { lookback: -3, tolerancePct: -1 },
      macd: { fast: 0, slow: "y", signal: 9 },
    },
    overlays: { ma: "yes", ema: true },
    showVolume: "no",
    indicator: "bogus",
  });
  assert.deepEqual(s.params.ma, [1, 1, 2]);
  assert.deepEqual(s.params.ema, [12, 26]);
  assert.deepEqual(s.params.boll, { period: 20, mult: 2 });
  assert.equal(s.params.sr.lookback, 5);
  assert.equal(s.params.sr.tolerancePct, 0.004);
  assert.deepEqual(s.params.macd, { fast: 1, slow: 26, signal: 9 });
  // 覆盖在默认上的合法覆盖仍然生效
  assert.equal(s.overlays.ema, true);
  assert.equal(s.overlays.ma, true);
  assert.equal(s.showVolume, true);
  assert.equal(s.indicator, "none");
});

test("部分设置对象缺省字段用默认值补齐", () => {
  const s = sanitizeIndicatorSettings({ params: { rsi: { period: 7 } }, indicator: "rsi" });
  assert.deepEqual(s.params.rsi, { period: 7 });
  assert.deepEqual(s.params.kdj, { period: 9, k: 3, d: 3 });
  assert.equal(s.params.volMa, 5);
  assert.equal(s.indicator, "rsi");
  assert.equal(s.showVolume, true);
});

test("storage 为 null 时读写均安全", () => {
  const loaded = loadIndicatorSettings(null);
  assert.deepEqual(loaded.params.ma, [5, 20, 60]);
  assert.doesNotThrow(() =>
    saveIndicatorSettings(
      {
        params: cloneIndicatorParams(),
        overlays: { ma: true, ema: false, boll: false, channel: false, sr: false },
        showVolume: true,
        indicator: "none",
      },
      null,
    ),
  );
  assert.doesNotThrow(() => loadIndicatorSettings());
});
