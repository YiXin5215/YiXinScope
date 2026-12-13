/**
 * 交易图表技术指标库。
 *
 * 全部为纯函数：输入 K 线序列，输出与输入等长的序列，预热期/无法计算的点为 null。
 * 约定：
 * - 均线类在样本不足时返回 null；EMA 采用国内行情软件常见口径（首根收盘价作为种子）。
 * - RSI/ATR 采用 Wilder 平滑；BOLL 使用总体标准差（除以 N）。
 * - KDJ 的 RSV 窗口包含当前 K 线，K/D 以 50 为初值。
 * - MACD 的柱值按国内习惯放大 2 倍。
 */

export type Series = Array<number | null>;

/** 指标计算只依赖 OHLCV，便于单测构造最小样本。 */
export interface OHLC {
  open: number;
  high: number;
  low: number;
  close: number;
  volume: number;
}

/** 主图叠加指标。 */
export type MainOverlay = "ma" | "ema" | "boll" | "channel" | "sr";

/** 副图指标。 */
export type SubIndicator = "none" | "macd" | "kdj" | "rsi" | "atr";

/** 指标参数；所有周期类参数均为正整数。 */
export interface IndicatorParams {
  ma: [number, number, number];
  ema: [number, number];
  boll: { period: number; mult: number };
  channel: { period: number };
  sr: { lookback: number; pivot: number; tolerancePct: number; maxLevels: number };
  macd: { fast: number; slow: number; signal: number };
  kdj: { period: number; k: number; d: number };
  rsi: { period: number };
  atr: { period: number };
  volMa: number;
}

export const DEFAULT_INDICATOR_PARAMS: IndicatorParams = {
  ma: [5, 20, 60],
  ema: [12, 26],
  boll: { period: 20, mult: 2 },
  channel: { period: 20 },
  sr: { lookback: 120, pivot: 3, tolerancePct: 0.004, maxLevels: 5 },
  macd: { fast: 12, slow: 26, signal: 9 },
  kdj: { period: 9, k: 3, d: 3 },
  rsi: { period: 14 },
  atr: { period: 14 },
  volMa: 5,
};

/** 深拷贝默认参数，避免 React 状态之间共享嵌套对象。 */
export function cloneIndicatorParams(src: IndicatorParams = DEFAULT_INDICATOR_PARAMS): IndicatorParams {
  return {
    ma: [...src.ma] as [number, number, number],
    ema: [...src.ema] as [number, number],
    boll: { ...src.boll },
    channel: { ...src.channel },
    sr: { ...src.sr },
    macd: { ...src.macd },
    kdj: { ...src.kdj },
    rsi: { ...src.rsi },
    atr: { ...src.atr },
    volMa: src.volMa,
  };
}

/** 指标设置整体：参数 + 主图显隐 + 成交量显隐 + 副图选择，作为持久化单元。 */
export interface IndicatorSettingsState {
  params: IndicatorParams;
  overlays: Record<MainOverlay, boolean>;
  showVolume: boolean;
  indicator: SubIndicator;
}

export const DEFAULT_OVERLAYS: Record<MainOverlay, boolean> = {
  ma: true,
  ema: false,
  boll: false,
  channel: false,
  sr: false,
};

export const MAIN_OVERLAYS: readonly MainOverlay[] = ["ma", "ema", "boll", "channel", "sr"];
export const SUB_INDICATORS: readonly SubIndicator[] = ["none", "macd", "kdj", "rsi", "atr"];

/** localStorage 键名；升版改字段结构时递增后缀并兼容旧数据。 */
export const INDICATOR_SETTINGS_KEY = "yixintrader.indicatorSettings.v1";

const isFiniteNumber = (v: unknown): v is number => typeof v === "number" && Number.isFinite(v);

function emptySeries(length: number): Series {
  return new Array<number | null>(length).fill(null);
}

/** 周期归一化：非有限值、0、负数一律视为 0（表示不可计算）。 */
export function normalizePeriod(period: number): number {
  if (!isFiniteNumber(period)) return 0;
  const n = Math.floor(period);
  return n > 0 ? n : 0;
}

/** 简单移动平均；窗口内任一值缺失则输出 null。 */
export function sma(values: readonly (number | null)[], period: number): Series {
  const n = normalizePeriod(period);
  const out = emptySeries(values.length);
  if (n === 0 || values.length === 0) return out;
  let sum = 0;
  let bad = 0;
  for (let i = 0; i < values.length; i += 1) {
    const v = values[i];
    if (isFiniteNumber(v)) sum += v;
    else bad += 1;
    if (i >= n) {
      const old = values[i - n];
      if (isFiniteNumber(old)) sum -= old;
      else bad -= 1;
    }
    if (i >= n - 1 && bad === 0) out[i] = sum / n;
  }
  return out;
}

/**
 * 指数移动平均：alpha = 2 / (period + 1)。
 * 第一个有效值直接作为种子，缺失值处输出 null 且不改变平滑状态。
 */
export function ema(values: readonly (number | null)[], period: number): Series {
  const n = normalizePeriod(period);
  const out = emptySeries(values.length);
  if (n === 0) return out;
  const alpha = 2 / (n + 1);
  let prev: number | null = null;
  for (let i = 0; i < values.length; i += 1) {
    const v = values[i];
    if (!isFiniteNumber(v)) continue;
    prev = prev === null ? v : alpha * v + (1 - alpha) * prev;
    out[i] = prev;
  }
  return out;
}

/** 滚动极值（单调队列，O(n)）；窗口内只统计有效值。 */
function rollingExtreme(
  values: readonly (number | null)[],
  period: number,
  wantMax: boolean,
): Series {
  const n = normalizePeriod(period);
  const out = emptySeries(values.length);
  if (n === 0) return out;
  const deque: number[] = [];
  let head = 0;
  for (let i = 0; i < values.length; i += 1) {
    const v = values[i];
    if (isFiniteNumber(v)) {
      while (deque.length > head) {
        const back = values[deque[deque.length - 1]] as number;
        if (wantMax ? back <= v : back >= v) deque.pop();
        else break;
      }
      deque.push(i);
    }
    while (deque.length > head && deque[head] <= i - n) head += 1;
    if (i >= n - 1 && deque.length > head) out[i] = values[deque[head]] as number;
  }
  return out;
}

/** 滚动最高值：预热期返回 null。 */
export function highest(values: readonly (number | null)[], period: number): Series {
  return rollingExtreme(values, period, true);
}

/** 滚动最低值：预热期返回 null。 */
export function lowest(values: readonly (number | null)[], period: number): Series {
  return rollingExtreme(values, period, false);
}

/** 布林带：中轨为 SMA，上下轨为 中轨 ± mult × 总体标准差。 */
export function bollinger(
  values: readonly (number | null)[],
  period: number,
  mult = 2,
): { mid: Series; upper: Series; lower: Series } {
  const n = normalizePeriod(period);
  const k = isFiniteNumber(mult) ? mult : 2;
  const mid = sma(values, n);
  const upper = emptySeries(values.length);
  const lower = emptySeries(values.length);
  if (n === 0) return { mid, upper, lower };
  let sum = 0;
  let sumSq = 0;
  let bad = 0;
  for (let i = 0; i < values.length; i += 1) {
    const v = values[i];
    if (isFiniteNumber(v)) {
      sum += v;
      sumSq += v * v;
    } else {
      bad += 1;
    }
    if (i >= n) {
      const old = values[i - n];
      if (isFiniteNumber(old)) {
        sum -= old;
        sumSq -= old * old;
      } else {
        bad -= 1;
      }
    }
    if (i >= n - 1 && bad === 0) {
      const mean = sum / n;
      const variance = Math.max(sumSq / n - mean * mean, 0);
      const sd = Math.sqrt(variance);
      upper[i] = mean + k * sd;
      lower[i] = mean - k * sd;
    }
  }
  return { mid, upper, lower };
}

/** 唐奇安价格通道：N 周期最高价/最低价与其中值。 */
export function donchian(
  highs: readonly (number | null)[],
  lows: readonly (number | null)[],
  period: number,
): { upper: Series; mid: Series; lower: Series } {
  const n = normalizePeriod(period);
  const upper = rollingExtreme(highs, n, true);
  const lower = rollingExtreme(lows, n, false);
  const mid: Series = upper.map((u, i) => {
    const l = lower[i];
    return isFiniteNumber(u) && isFiniteNumber(l) ? (u + l) / 2 : null;
  });
  return { upper, mid, lower };
}

/** 真实波幅：首根取 high-low，其余取三者最大值。 */
export function trueRange(bars: readonly OHLC[]): number[] {
  return bars.map((b, i) => {
    if (i === 0) return b.high - b.low;
    const pc = bars[i - 1].close;
    return Math.max(b.high - b.low, Math.abs(b.high - pc), Math.abs(b.low - pc));
  });
}

/** ATR：首个值取其前 N 个真实波幅的均值，之后按 Wilder 平滑。 */
export function atr(bars: readonly OHLC[], period: number): Series {
  const n = normalizePeriod(period);
  const tr = trueRange(bars);
  const out = emptySeries(bars.length);
  if (n === 0 || tr.length < n) return out;
  let sum = 0;
  for (let i = 0; i < n; i += 1) {
    if (!isFiniteNumber(tr[i])) return out;
    sum += tr[i];
  }
  let value = sum / n;
  out[n - 1] = value;
  for (let i = n; i < tr.length; i += 1) {
    if (!isFiniteNumber(tr[i])) continue;
    value = (value * (n - 1) + tr[i]) / n;
    out[i] = value;
  }
  return out;
}

/** RSI 数值换算：无波动返回 50，只有上涨返回 100，只有下跌返回 0。 */
function rsiValue(avgGain: number, avgLoss: number): number {
  if (avgGain === 0 && avgLoss === 0) return 50;
  if (avgLoss === 0) return 100;
  if (avgGain === 0) return 0;
  return 100 - 100 / (1 + avgGain / avgLoss);
}

/** RSI（Wilder）：首个值出现在下标 period。 */
export function rsi(closes: readonly (number | null)[], period: number): Series {
  const n = normalizePeriod(period);
  const out = emptySeries(closes.length);
  if (n === 0 || closes.length < n + 1) return out;
  let gain = 0;
  let loss = 0;
  for (let i = 1; i <= n; i += 1) {
    const cur = closes[i];
    const prev = closes[i - 1];
    if (!isFiniteNumber(cur) || !isFiniteNumber(prev)) return out;
    const d = cur - prev;
    if (d >= 0) gain += d;
    else loss -= d;
  }
  let avgGain = gain / n;
  let avgLoss = loss / n;
  out[n] = rsiValue(avgGain, avgLoss);
  for (let i = n + 1; i < closes.length; i += 1) {
    const cur = closes[i];
    const prev = closes[i - 1];
    if (!isFiniteNumber(cur) || !isFiniteNumber(prev)) continue;
    const d = cur - prev;
    avgGain = (avgGain * (n - 1) + Math.max(d, 0)) / n;
    avgLoss = (avgLoss * (n - 1) + Math.max(-d, 0)) / n;
    out[i] = rsiValue(avgGain, avgLoss);
  }
  return out;
}

/** MACD：DIF = EMA(fast) - EMA(slow)，DEA = EMA(DIF, signal)，柱 = (DIF - DEA) × 2。 */
export function macd(
  closes: readonly (number | null)[],
  fast = 12,
  slow = 26,
  signal = 9,
): { dif: Series; dea: Series; hist: Series } {
  const f = normalizePeriod(fast) || 12;
  const s = normalizePeriod(slow) || 26;
  const g = normalizePeriod(signal) || 9;
  const fastLine = ema(closes, f);
  const slowLine = ema(closes, s);
  const dif: Series = closes.map((_, i) => {
    const a = fastLine[i];
    const b = slowLine[i];
    return isFiniteNumber(a) && isFiniteNumber(b) ? a - b : null;
  });
  const dea = ema(dif, g);
  const hist: Series = dif.map((v, i) => {
    const d = dea[i];
    return isFiniteNumber(v) && isFiniteNumber(d) ? (v - d) * 2 : null;
  });
  return { dif, dea, hist };
}

/** KDJ：RSV = (C - LLV) / (HHV - LLV) × 100，K/D 递推，J = 3K - 2D。 */
export function kdj(
  bars: readonly OHLC[],
  period = 9,
  kSmooth = 3,
  dSmooth = 3,
): { k: Series; d: Series; j: Series } {
  const n = normalizePeriod(period) || 9;
  const ks = normalizePeriod(kSmooth) || 3;
  const ds = normalizePeriod(dSmooth) || 3;
  const k = emptySeries(bars.length);
  const d = emptySeries(bars.length);
  const j = emptySeries(bars.length);
  if (bars.length === 0) return { k, d, j };
  const hh = rollingExtreme(
    bars.map((b) => b.high),
    n,
    true,
  );
  const ll = rollingExtreme(
    bars.map((b) => b.low),
    n,
    false,
  );
  let prevK = 50;
  let prevD = 50;
  for (let i = n - 1; i < bars.length; i += 1) {
    const hi = hh[i];
    const lo = ll[i];
    const close = bars[i].close;
    if (!isFiniteNumber(hi) || !isFiniteNumber(lo) || !isFiniteNumber(close)) continue;
    const range = hi - lo;
    const rsv = range > 0 ? ((close - lo) / range) * 100 : 50;
    const curK = ((ks - 1) * prevK + rsv) / ks;
    const curD = ((ds - 1) * prevD + curK) / ds;
    prevK = curK;
    prevD = curD;
    k[i] = curK;
    d[i] = curD;
    j[i] = 3 * curK - 2 * curD;
  }
  return { k, d, j };
}

export interface SROptions {
  /** 参与统计的最近 K 线数量。 */
  lookback?: number;
  /** 分形强度：左右各比较多少根。 */
  pivot?: number;
  /** 价格聚类容差（相对值，0.004 表示 0.4%）。 */
  tolerancePct?: number;
  /** 最多返回的价位数量。 */
  maxLevels?: number;
}

export interface SRLevel {
  price: number;
  kind: "support" | "resistance";
  touches: number;
}

/**
 * 支撑/阻力位：在最近 lookback 根 K 线中寻找分形高低点，
 * 将价格相近的拐点聚类，按触碰次数与离现价远近排序。
 * 现价下方为支撑，上方为阻力。
 */
export function supportResistance(bars: readonly OHLC[], options: SROptions = {}): SRLevel[] {
  if (bars.length === 0) return [];
  const pivot = Math.max(1, normalizePeriod(options.pivot ?? 3) || 3);
  const lookback = Math.max(pivot * 2 + 1, normalizePeriod(options.lookback ?? 120) || 120);
  const tolRaw = options.tolerancePct;
  const tol = isFiniteNumber(tolRaw) && tolRaw > 0 ? tolRaw : 0.004;
  const maxLevels = Math.max(1, normalizePeriod(options.maxLevels ?? 5) || 5);
  const last = bars[bars.length - 1].close;
  if (!isFiniteNumber(last)) return [];

  const from = Math.max(0, bars.length - lookback);
  const to = bars.length - 1 - pivot;
  const prices: number[] = [];
  for (let i = from + pivot; i <= to; i += 1) {
    const bar = bars[i];
    let isHigh = true;
    let isLow = true;
    for (let j = i - pivot; j <= i + pivot; j += 1) {
      if (j === i) continue;
      const other = bars[j];
      if (other.high > bar.high) isHigh = false;
      if (other.low < bar.low) isLow = false;
      if (!isHigh && !isLow) break;
    }
    if (isHigh) prices.push(bar.high);
    if (isLow) prices.push(bar.low);
  }
  if (prices.length === 0) return [];

  prices.sort((a, b) => a - b);
  const clusters: Array<{ sum: number; count: number; max: number }> = [];
  for (const price of prices) {
    const cur = clusters[clusters.length - 1];
    if (cur && (price - cur.max) / Math.max(cur.max, Number.EPSILON) <= tol) {
      cur.sum += price;
      cur.count += 1;
      cur.max = price;
    } else {
      clusters.push({ sum: price, count: 1, max: price });
    }
  }

  const levels: SRLevel[] = clusters.map((c) => {
    const price = c.sum / c.count;
    return {
      price,
      kind: price <= last ? "support" : "resistance",
      touches: c.count,
    };
  });
  levels.sort(
    (a, b) => b.touches - a.touches || Math.abs(a.price - last) - Math.abs(b.price - last),
  );
  return levels.slice(0, maxLevels);
}

/* ========================= 指标设置持久化 ========================= */

const objOr = (v: unknown): Record<string, unknown> =>
  typeof v === "object" && v !== null ? (v as Record<string, unknown>) : {};

/** 非法/缺失时回退默认值；整数类参数夹取下限。 */
const intOr = (def: number, v: unknown, min = 1): number => {
  if (!isFiniteNumber(v)) return def;
  const n = Math.floor(v);
  return n >= min ? n : min;
};

const numOr = (def: number, v: unknown, min: number): number =>
  isFiniteNumber(v) && v >= min ? v : def;

const boolOr = (def: boolean, v: unknown): boolean => (typeof v === "boolean" ? v : def);

/**
 * 把任意来源（localStorage/旧版本/手工篡改）的设置对象归一化为合法设置。
 * 只做字段级校验与兜底，任何字段损坏都不影响其余字段恢复。
 */
export function sanitizeIndicatorSettings(raw: unknown): IndicatorSettingsState {
  const src = objOr(raw);
  const p = objOr(src.params);
  const d = DEFAULT_INDICATOR_PARAMS;

  const tuple3 = (v: unknown, def: [number, number, number]): [number, number, number] => {
    if (Array.isArray(v) && v.length === 3) {
      return [intOr(def[0], v[0]), intOr(def[1], v[1]), intOr(def[2], v[2])];
    }
    return [...def];
  };
  const tuple2 = (v: unknown, def: [number, number]): [number, number] => {
    if (Array.isArray(v) && v.length === 2) {
      return [intOr(def[0], v[0]), intOr(def[1], v[1])];
    }
    return [...def];
  };

  const boll = objOr(p.boll);
  const channel = objOr(p.channel);
  const sr = objOr(p.sr);
  const macdP = objOr(p.macd);
  const kdjP = objOr(p.kdj);
  const rsiP = objOr(p.rsi);
  const atrP = objOr(p.atr);

  const rawOverlays = objOr(src.overlays);
  const overlays = { ...DEFAULT_OVERLAYS };
  for (const key of MAIN_OVERLAYS) {
    overlays[key] = boolOr(DEFAULT_OVERLAYS[key], rawOverlays[key]);
  }

  const indicator = SUB_INDICATORS.includes(src.indicator as SubIndicator)
    ? (src.indicator as SubIndicator)
    : "none";

  return {
    params: {
      ma: tuple3(p.ma, d.ma),
      ema: tuple2(p.ema, d.ema),
      boll: {
        period: intOr(d.boll.period, boll.period),
        mult: numOr(d.boll.mult, boll.mult, 0.1),
      },
      channel: { period: intOr(d.channel.period, channel.period) },
      sr: {
        lookback: intOr(d.sr.lookback, sr.lookback, 5),
        pivot: intOr(d.sr.pivot, sr.pivot),
        tolerancePct: numOr(d.sr.tolerancePct, sr.tolerancePct, 0.0001),
        maxLevels: intOr(d.sr.maxLevels, sr.maxLevels),
      },
      macd: {
        fast: intOr(d.macd.fast, macdP.fast),
        slow: intOr(d.macd.slow, macdP.slow),
        signal: intOr(d.macd.signal, macdP.signal),
      },
      kdj: {
        period: intOr(d.kdj.period, kdjP.period),
        k: intOr(d.kdj.k, kdjP.k),
        d: intOr(d.kdj.d, kdjP.d),
      },
      rsi: { period: intOr(d.rsi.period, rsiP.period) },
      atr: { period: intOr(d.atr.period, atrP.period) },
      volMa: intOr(d.volMa, p.volMa),
    },
    overlays,
    showVolume: boolOr(true, src.showVolume),
    indicator,
  };
}

function defaultStorage(): Storage | null {
  try {
    if (typeof localStorage !== "undefined") return localStorage;
  } catch {
    /* 隐私模式下访问 localStorage 可能抛错 */
  }
  return null;
}

/**
 * 读取持久化的指标设置；任何解析/结构错误都回退默认设置，保证图表可正常打开。
 * storage 参数可注入以便测试；默认使用浏览器 localStorage（不可用时返回默认值）。
 */
export function loadIndicatorSettings(
  storage: Storage | null = defaultStorage(),
): IndicatorSettingsState {
  if (!storage) return sanitizeIndicatorSettings(null);
  try {
    const raw = storage.getItem(INDICATOR_SETTINGS_KEY);
    if (!raw) return sanitizeIndicatorSettings(null);
    return sanitizeIndicatorSettings(JSON.parse(raw));
  } catch {
    return sanitizeIndicatorSettings(null);
  }
}

/** 写入指标设置；写入失败（配额/隐私模式）静默忽略，不影响图表运行。 */
export function saveIndicatorSettings(
  state: IndicatorSettingsState,
  storage: Storage | null = defaultStorage(),
): void {
  if (!storage) return;
  try {
    storage.setItem(INDICATOR_SETTINGS_KEY, JSON.stringify(state));
  } catch {
    /* 静默忽略写入失败 */
  }
}
