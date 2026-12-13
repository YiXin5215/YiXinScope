import { useCallback, useEffect, useRef, useSyncExternalStore } from "react";
import { api, onMdBar, onMdStatus, onMdTick } from "../api";
import { errorText } from "../format";
import type { InstrumentSpec, MarketQuote, MarketView, MdBar, MdTick } from "../types";
import type { TapeTick } from "../components/Trading";
import type { WatchRow } from "../components/Watchlist";
import { useDataRevision } from "./useDataRevision";
import {
  HIDDEN_KEY,
  WATCH_KEY,
  isOptionCode,
  loadList,
  loadSelection,
  productOf,
  saveList,
  saveSelection,
  type MarketSelection,
} from "../watchlist";

export interface FocusRequest {
  code: string;
  nonce: number;
}

const periodList = (quotes: MarketQuote[], instrument: string): string[] => {
  const out: string[] = [];
  for (const q of quotes) {
    if (q.instrument === instrument && !out.includes(q.period)) out.push(q.period);
  }
  return out;
};

/** 当前选中合约可用的周期列表（低频变化，供图表页签等订阅）。 */
export function selectPeriods(s: MarketState): string[] {
  return s.selected ? periodList(s.quotes, s.selected.instrument) : [];
}

/** 自选/订阅清单的合约代码（低频变化，供自动订阅与标题计数订阅）。 */
export function selectWatchCodes(s: MarketState): string[] {
  const codes = new Set<string>();
  for (const q of s.quotes) codes.add(q.instrument);
  for (const c of s.custom) codes.add(c);
  for (const h of s.hidden) codes.delete(h);
  return [...codes];
}

/** 把一条实时 tick 合并进行情视图：更新尾根 K 线与当日汇总。 */
function applyTick(v: MarketView | null, t: MdTick, tickSize: number): MarketView {
  if (!v) {
    return {
      instrument: t.instrument,
      name: "",
      period: "1d",
      tick_size: tickSize,
      bars: [],
      last: t.last,
      prev_close: t.pre_close,
      change: t.change,
      change_pct: t.change_pct,
      open: t.open,
      high: t.high,
      low: t.low,
      volume: t.volume,
      open_interest: t.open_interest,
    };
  }
  const bars = v.period === "1m" ? v.bars : [...v.bars];
  const last = bars[bars.length - 1];
  // 1 分钟线由后端合成后通过 md-bar 精确写入；这里不再用 tick 粗改尾根，
  // 否则跨分钟的第一笔会把上一根的收盘价改错。
  if (last && v.period !== "1m") {
    bars[bars.length - 1] = {
      ...last,
      close: t.last,
      high: Math.max(last.high, t.last),
      low: Math.min(last.low, t.last),
      open_interest: t.open_interest,
    };
  }
  return {
    ...v,
    bars,
    last: t.last,
    change: t.change,
    change_pct: t.change_pct,
    high: v.high === null ? t.high : Math.max(v.high, t.high),
    low: v.low === null ? t.low : Math.min(v.low, t.low),
    volume: t.volume,
    open_interest: t.open_interest,
  };
}

const nowText = () =>
  new Date().toLocaleTimeString("zh-CN", {
    hour12: false,
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
  });

// ---------------------------------------------------------------------------
// 模块级行情 store
//
// 行情状态与 React 组件树解耦：tick 只通知真正订阅了行情的页面，
// 不再经 App 的 setState 牵动整个应用重渲染。App 只调用 `useMarketSync`
// 完成账户/规格/焦点接线，页面各自用 `useMarketSelector` 订阅需要的切片。
// ---------------------------------------------------------------------------

export interface MarketState {
  quotes: MarketQuote[];
  custom: string[];
  hidden: string[];
  selected: MarketSelection | null;
  extraSpecs: InstrumentSpec[];
  view: MarketView | null;
  error: string;
  loading: boolean;
  live: boolean;
  liveMsg: string;
  /** 行情健康度：延迟（ms）、距上一条 tick 的秒数、交易时段内是否断流。 */
  mdLatencyMs: number | null;
  mdTickAgeSecs: number | null;
  mdStale: boolean;
  depth: MdTick | null;
  ticks: TapeTick[];
  /** 各合约最近一条实时行情（含买卖盘）：按合约取价的页面直接读取。 */
  latestTicks: Record<string, MdTick>;
  updatedAt: string;
}

let state: MarketState = {
  quotes: [],
  custom: loadList(WATCH_KEY),
  hidden: loadList(HIDDEN_KEY),
  selected: loadSelection(),
  extraSpecs: [],
  view: null,
  error: "",
  loading: false,
  live: false,
  liveMsg: "",
  mdLatencyMs: null,
  mdTickAgeSecs: null,
  mdStale: false,
  depth: null,
  ticks: [],
  latestTicks: {},
  updatedAt: "",
};

const listeners = new Set<() => void>();

function emit() {
  for (const listener of listeners) listener();
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

/** 当前选中合约：tick 处理里高频读取，单独缓存避免每次都解构。 */
let selectedRef: string | null = state.selected?.instrument ?? null;

/** 每个合约最近一条实时 tick：重新拉取历史 K 线后用它覆盖磁盘旧价。 */
const tickRef = new Map<string, MdTick>();
/** 页面按需关注的合约：只影响订阅，不写入自选列表。 */
const requestedRef = new Set<string>();
const startedRef = new Set<string>();
const retryRef = new Map<string, number>();

/** 全局规格索引：期货规格 + 按需补拉的期权规格。 */
let instrumentsCfg: InstrumentSpec[] = [];
let allSpecs: InstrumentSpec[] = [];
let specById = new Map<string, InstrumentSpec>();

/** 行情源账户；undefined 表示仅本地数据。 */
let currentAccount: string | undefined;
let prevAccount: string | undefined;

function rebuildSpecs() {
  const extra = state.extraSpecs;
  allSpecs = extra.length ? [...instrumentsCfg, ...extra] : instrumentsCfg;
  specById = new Map<string, InstrumentSpec>();
  for (const spec of allSpecs) specById.set(spec.id, spec);
}

function patch(update: Partial<MarketState>) {
  state = { ...state, ...update };
  selectedRef = state.selected?.instrument ?? null;
  if ("extraSpecs" in update) rebuildSpecs();
  emit();
  if ("custom" in update || "selected" in update) void syncMissingSpecs();
}

function setError(message: string) {
  patch({ error: message });
}

function setSelected(next: MarketSelection | null) {
  if (next === state.selected) return;
  saveSelection(next);
  patch({ selected: next });
}

function specOf(id: string): InstrumentSpec | undefined {
  const exact = specById.get(id);
  if (exact) return exact;
  // 期权只做精确匹配，避免未导入时误用同品种期货规格。
  if (isOptionCode(id)) return undefined;
  return allSpecs.find((s) => s.id === productOf(id));
}

function tickSizeOf(id: string): number | undefined {
  return specOf(id)?.tick_size;
}

/** 期权合约数量大，只在自选/当前选中出现时按需拉取规格。 */
async function syncMissingSpecs() {
  const known = new Set(instrumentsCfg.map((s) => s.id));
  const ids = new Set<string>();
  for (const id of state.custom) {
    if (isOptionCode(id) && !known.has(id)) ids.add(id);
  }
  if (state.selected && isOptionCode(state.selected.instrument) && !known.has(state.selected.instrument)) {
    ids.add(state.selected.instrument);
  }
  const have = new Set(state.extraSpecs.map((s) => s.id));
  const need = [...ids].filter((id) => !have.has(id));
  if (need.length === 0) return;
  try {
    const list = await Promise.all(need.map((id) => api.instrumentSpec(id)));
    const existing = new Set(state.extraSpecs.map((s) => s.id));
    const add = list.filter((s): s is InstrumentSpec => !!s && !existing.has(s.id));
    if (add.length === 0) return;
    patch({ extraSpecs: [...state.extraSpecs, ...add] });
  } catch {
    // 规格拉取失败不阻塞行情，等待下次自选/选中变化再试。
  }
}

async function refreshOverview() {
  try {
    const list = await api.marketOverview();
    // 请求期间用户可能已经切换合约/自选：以最新状态为准，避免旧请求覆盖新选择。
    const { hidden, custom, selected } = state;
    let next = selected;
    if (!next || hidden.includes(next.instrument)) {
      const visible = list.filter((q) => !hidden.includes(q.instrument));
      const first = visible.find((q) => q.period === "1d") ?? visible[0];
      if (first) {
        next = { instrument: first.instrument, period: first.period };
      } else {
        const code = custom.find((c) => !hidden.includes(c));
        next = code ? { instrument: code, period: "1d" } : null;
      }
    } else {
      const available = list.filter((q) => q.instrument === next!.instrument);
      if (available.length === 0) {
        // 已订阅但尚未落库的自选合约：保留选择，等待推送建图。
        if (!custom.includes(next.instrument)) next = null;
      } else if (!available.some((q) => q.period === next!.period)) {
        const fallback = available.find((q) => q.period === "1d") ?? available[0];
        next = { instrument: next.instrument, period: fallback.period };
      }
    }
    if (next !== selected) saveSelection(next);
    patch({ quotes: list, selected: next, error: "", updatedAt: nowText() });
  } catch (e) {
    patch({ error: errorText(e) });
  }
}

async function loadMarket(instrument: string, period: string) {
  patch({ loading: true });
  try {
    const data = await api.getMarket(instrument, period);
    // 推送期间重新拉历史时，磁盘里的尾根收盘价可能是旧的，
    // 用最近一条 tick 覆盖，避免价格先回退再被下一笔 tick 拉回。
    const tick = tickRef.get(instrument);
    patch({
      view: tick ? applyTick(data, tick, tickSizeOf(instrument) ?? data.tick_size) : data,
      error: "",
    });
  } catch (e) {
    patch({ view: null, error: errorText(e) });
  } finally {
    patch({ loading: false });
  }
}

function pick(instrument: string) {
  const periods = periodList(state.quotes, instrument);
  const period = periods.includes("1d") ? "1d" : (periods[0] ?? "1d");
  saveSelection({ instrument, period });
  patch({ selected: { instrument, period }, depth: null, ticks: [] });
  // 推送中切换合约：复用已启动的行情网关动态追加订阅。
  if (state.live && currentAccount) {
    void api.mdSubscribe(instrument, currentAccount).catch((e) => setError(errorText(e)));
  }
}

async function focusInstrument(raw: string) {
  try {
    const code = await api.normalizeInstrument(raw);
    const custom = state.custom.includes(code) ? state.custom : [...state.custom, code];
    saveList(WATCH_KEY, custom);
    const hidden = state.hidden.filter((v) => v !== code);
    saveList(HIDDEN_KEY, hidden);
    const periods = periodList(state.quotes, code);
    const period = periods.includes("1d") ? "1d" : (periods[0] ?? "1d");
    saveSelection({ instrument: code, period });
    patch({
      custom,
      hidden,
      selected: { instrument: code, period },
      depth: null,
      ticks: [],
      error: "",
    });
    if (state.live && currentAccount) {
      await api.mdSubscribe(code, currentAccount);
    }
  } catch (e) {
    setError(errorText(e));
  }
}

async function startLive(instrument: string) {
  try {
    patch({ liveMsg: "连接中…" });
    await api.mdStart(instrument, currentAccount || undefined);
  } catch (e) {
    patch({ live: false, liveMsg: "", error: errorText(e) });
  }
}

async function toggleLive() {
  if (state.live) {
    await api.mdStop().catch(() => undefined);
    patch({ live: false, liveMsg: "已停止推送" });
    return;
  }
  if (state.selected) await startLive(state.selected.instrument);
}

/**
 * 按需订阅一组合约（不改自选）：网关未启动时顺带拉起，已启动则动态追加。
 * 并发首次订阅时后端只允许一个请求拉起网关，其余会返回「行情正在推送」，
 * 失败必须退避重试，否则那条腿会永久没有行情。
 */
function ensureSubscribed(codes: string[]) {
  for (const code of codes) {
    const id = code.trim();
    if (!id || startedRef.has(id)) continue;
    requestedRef.add(id);
    startedRef.add(id);
    void api.mdSubscribe(id, currentAccount || undefined).catch((e) => {
      startedRef.delete(id);
      const tries = (retryRef.get(id) ?? 0) + 1;
      retryRef.set(id, tries);
      if (tries > 3) {
        setError(errorText(e));
        return;
      }
      // 退避重试：第二次起网关已就绪，会走动态追加而不是再次抢启动。
      window.setTimeout(() => ensureSubscribed([id]), 400 * tries);
    });
  }
}

/** 添加自选 = 立即订阅（未连接时按当前行情环境启动网关）。 */
async function addWatch(raw: string) {
  const code = raw.trim();
  if (!code) return;
  try {
    const normalized = await api.normalizeInstrument(code);
    const custom = state.custom.includes(normalized) ? state.custom : [...state.custom, normalized];
    saveList(WATCH_KEY, custom);
    const hidden = state.hidden.filter((v) => v !== normalized);
    saveList(HIDDEN_KEY, hidden);
    saveSelection({ instrument: normalized, period: "1d" });
    patch({ custom, hidden, selected: { instrument: normalized, period: "1d" }, error: "" });
    if (currentAccount) {
      try {
        await api.mdSubscribe(normalized, currentAccount);
      } catch (e) {
        setError(errorText(e));
      }
    }
  } catch (e) {
    setError(errorText(e));
  }
}

/** 删除自选 = 取消订阅；本地数据集合约同时隐藏，避免再次自动出现。 */
function removeWatch(code: string) {
  const custom = state.custom.filter((v) => v !== code);
  saveList(WATCH_KEY, custom);
  let hidden = state.hidden;
  if (state.quotes.some((q) => q.instrument === code) && !hidden.includes(code)) {
    hidden = [...hidden, code];
    saveList(HIDDEN_KEY, hidden);
  }
  const selected = state.selected?.instrument === code ? null : state.selected;
  if (selected !== state.selected) saveSelection(selected);
  patch({
    custom,
    hidden,
    selected,
    ...(selected ? {} : { depth: null, ticks: [] }),
  });
  void api.mdUnsubscribe(code).catch((e) => setError(errorText(e)));
}

/** 首次与切换行情源后的订阅恢复；切换时先停旧连接，再按新账户重订自选与页面关注合约。 */
let accountReady = false;

async function syncSource(next: string | undefined) {
  const first = !accountReady;
  accountReady = true;
  if (!first && prevAccount === next) return;
  const changed = !first && prevAccount !== next;
  prevAccount = next;
  currentAccount = next;
  if (changed) {
    await api.mdStop().catch(() => undefined);
    // 换账户后旧网关的 tick 不再代表当前行情，清空缓存避免价格串台。
    tickRef.clear();
    startedRef.clear();
    retryRef.clear();
    patch({ latestTicks: {}, live: false, liveMsg: "" });
  }
  if (!next) return;
  // 自选 + 页面按需关注 + 当前选中合约一并恢复订阅：
  // 自选为空时也能让盘口/成交明细拿到实时行情。
  const codes = new Set([...state.custom, ...requestedRef]);
  if (state.selected?.instrument) codes.add(state.selected.instrument);
  for (const code of codes) {
    try {
      await api.mdSubscribe(code, next);
    } catch (e) {
      setError(errorText(e));
    }
  }
}

/** 规格在渲染期同步：子页面本次渲染即可用最新规格格式化价格/手数。 */
function applyInstruments(next: InstrumentSpec[]) {
  if (instrumentsCfg === next) return;
  instrumentsCfg = next;
  rebuildSpecs();
}

function handleTick(t: MdTick) {
  tickRef.set(t.instrument, t);
  const s = state;
  // 同一合约在概览里有多条周期报价（1m/5m/…/1d），自选表读的是 1d 那条，
  // 因此 tick 必须更新该合约的全部周期条目，只改第一条会让自选价格停住不动。
  // 引用稳定：值未变的条目保持原对象，整组无变化时沿用原数组。
  let found = false;
  let changed = false;
  const nextQuotes = s.quotes.map((q) => {
    if (q.instrument !== t.instrument) return q;
    found = true;
    if (
      q.last === t.last &&
      q.change_pct === t.change_pct &&
      q.volume === t.volume &&
      q.open_interest === t.open_interest
    ) {
      return q;
    }
    changed = true;
    return {
      ...q,
      last: t.last,
      change_pct: t.change_pct,
      volume: t.volume,
      open_interest: t.open_interest,
    };
  });
  if (!found) {
    nextQuotes.push({
      instrument: t.instrument,
      period: "1d",
      last: t.last,
      change_pct: t.change_pct,
      volume: t.volume,
      open_interest: t.open_interest,
    });
  }
  patch({
    quotes: found ? (changed ? nextQuotes : s.quotes) : nextQuotes,
    latestTicks: { ...s.latestTicks, [t.instrument]: t },
    ...(t.instrument === selectedRef
      ? {
          depth: t,
          ticks: (() => {
            const before = s.ticks[0]?.price;
            const dir = before === undefined || before === t.last ? 0 : t.last > before ? 1 : -1;
            return [{ dt: t.dt, price: t.last, volume: t.volume, dir }, ...s.ticks].slice(0, 50);
          })(),
          view:
            s.view && s.view.instrument !== t.instrument
              ? s.view
              : applyTick(s.view, t, tickSizeOf(t.instrument) ?? s.view?.tick_size ?? 0),
        }
      : {}),
  });
}

function handleStatus(status: {
  running: boolean;
  message: string;
  latency_ms?: number | null;
  tick_age_secs?: number | null;
  stale?: boolean;
}) {
  // 网关被别处停掉（停止推送/切换行情源）后清空订阅记录，下次交互能自愈重订。
  if (!status.running) startedRef.clear();
  patch({
    live: status.running,
    liveMsg: status.message,
    mdLatencyMs: status.latency_ms ?? null,
    mdTickAgeSecs: status.tick_age_secs ?? null,
    mdStale: status.stale ?? false,
  });
}

/** 后端由 tick 合成的 1 分钟 K 线：同分钟覆盖尾根，跨分钟追加新根。 */
function handleBar(bar: MdBar) {
  const v = state.view;
  if (!v || v.instrument !== bar.instrument || v.period !== "1m") return;
  const bars = [...v.bars];
  const last = bars[bars.length - 1];
  const next = {
    dt: bar.dt,
    open: bar.open,
    high: bar.high,
    low: bar.low,
    close: bar.close,
    volume: bar.volume,
    open_interest: bar.open_interest,
  };
  if (last && last.dt === bar.dt) {
    bars[bars.length - 1] = next;
  } else if (!last || last.dt < bar.dt) {
    bars.push(next);
    if (bars.length > 2000) bars.splice(0, bars.length - 2000);
  } else {
    return;
  }
  patch({ view: { ...v, bars } });
}

/** 自选行缓存：未变化的行复用上一轮对象，配合 WatchRowView 的 memo 只重渲染命中的行。 */
const prevRowsRef = new Map<string, WatchRow>();

function deriveWatchRows(quotes: MarketQuote[], custom: string[], hidden: string[]): WatchRow[] {
  const map = new Map<string, MarketQuote>();
  for (const q of quotes) {
    const prev = map.get(q.instrument);
    if (!prev || q.period === "1d") map.set(q.instrument, q);
  }
  const codes = new Set([...map.keys(), ...custom]);
  for (const code of hidden) codes.delete(code);
  const rows = [...codes]
    .sort((a, b) => a.localeCompare(b))
    .map((instrument) => {
      const quote = map.get(instrument) ?? null;
      const name = specOf(instrument)?.name ?? "";
      const old = prevRowsRef.get(instrument);
      if (old && old.quote === quote && old.name === name) return old;
      return { instrument, name, quote };
    });
  prevRowsRef.clear();
  for (const row of rows) prevRowsRef.set(row.instrument, row);
  return rows;
}

/** 自选行选择器：未变化的行复用旧引用，配合按元素比较过滤无关 tick。 */
export function selectWatchRows(s: MarketState): WatchRow[] {
  return deriveWatchRows(s.quotes, s.custom, s.hidden);
}

/**
 * 细粒度订阅：只有选择器结果变化时才重渲染。
 *
 * 选择器常写成内联箭头函数，每次渲染引用都会变，因此不能用 `useCallback`
 * 包选择器生成 getSnapshot（那会导致每次渲染重新订阅）。这里把选择器放进
 * ref，getSnapshot 保持稳定，并用 isEqual 缓存上一次结果：
 * 派生对象（如 `{a, b}`）只要内容不变就复用旧引用，避免 React 反复重渲染。
 */
export function useMarketSelector<T>(
  selector: (s: MarketState) => T,
  isEqual: (a: T, b: T) => boolean = Object.is,
): T {
  const selectorRef = useRef(selector);
  selectorRef.current = selector;
  const equalRef = useRef(isEqual);
  equalRef.current = isEqual;
  const cacheRef = useRef<{ has: boolean; value: T }>({ has: false, value: undefined as never });
  const getSnapshot = useCallback(() => {
    const next = selectorRef.current(state);
    const cache = cacheRef.current;
    if (cache.has && equalRef.current(cache.value, next)) return cache.value;
    cacheRef.current = { has: true, value: next };
    return next;
  }, []);
  return useSyncExternalStore(subscribe, getSnapshot);
}

/**
 * 行情动作集：模块级稳定引用，可直接放进 effect 依赖，
 * 页面无需再通过订阅整份快照来取函数。
 */
export const marketApi = {
  setSelected,
  setError,
  refreshOverview,
  loadMarket,
  pick,
  ensureSubscribed,
  addWatch,
  removeWatch,
  toggleLive,
  focusInstrument,
  specOf,
  tickSizeOf,
};

/**
 * 行情接线：在 App 顶层调用一次，负责账户切换、规格注入、焦点请求与事件订阅。
 * 不返回行情数据，因此 tick 不会引起 App 重渲染。
 */
export function useMarketSync({
  account,
  instruments,
  focus,
}: {
  account?: string;
  instruments: InstrumentSpec[];
  focus?: FocusRequest | null;
}) {
  const custom = useMarketSelector((s) => s.custom);
  const hidden = useMarketSelector((s) => s.hidden);
  const selected = useMarketSelector((s) => s.selected);
  const quoteCount = useMarketSelector((s) => s.quotes.length);
  const dataRevision = useDataRevision();
  const seenRevision = useRef(0);
  const focusNonce = useRef(-1);

  // React 先执行子组件的 effect 再执行父组件：页面挂载时就会订阅合约、
  // 读取规格，因此账户与规格必须在渲染期同步到模块，不能等到下面的 effect。
  currentAccount = account;
  applyInstruments(instruments);

  // 期货规格变化后补拉缺失的期权规格。
  useEffect(() => {
    void syncMissingSpecs();
  }, [instruments]);

  // 实时推送：只注册一次，生命周期与应用一致。
  useEffect(() => {
    const unTick = onMdTick(handleTick);
    const unStatus = onMdStatus(handleStatus);
    const unBar = onMdBar(handleBar);
    return () => {
      void unTick.then((off) => off());
      void unStatus.then((off) => off());
      void unBar.then((off) => off());
    };
  }, []);

  // 首次进入与自选/隐藏变化时刷新报价总览。
  useEffect(() => {
    void refreshOverview();
  }, [custom, hidden]);

  // 数据被导入/删除/更新后（含在其它页面操作），报价与当前图表自动刷新。
  useEffect(() => {
    if (dataRevision === 0 || dataRevision === seenRevision.current) return;
    seenRevision.current = dataRevision;
    void refreshOverview();
    const cur = state.selected;
    if (cur) void loadMarket(cur.instrument, cur.period);
  }, [dataRevision]);

  // 选中合约或可用报价数量变化时加载对应的历史 K 线。
  useEffect(() => {
    if (!selected) {
      patch({ view: null });
      return;
    }
    // 订阅了但还没落库时先保持空图，收到 tick 后会由推送直接构建视图。
    if (periodList(state.quotes, selected.instrument).length === 0) {
      patch({ view: null });
      return;
    }
    void loadMarket(selected.instrument, selected.period);
    // quotes 只关心数据集数量变化，避免每个 tick 都重新拉 K 线。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [selected, quoteCount]);

  // 命令面板等跨页跳转时的合约定位。
  useEffect(() => {
    if (!focus || focus.nonce === focusNonce.current) return;
    focusNonce.current = focus.nonce;
    void focusInstrument(focus.code);
  }, [focus]);

  // 右上角切换行情源后重建行情网关。
  useEffect(() => {
    void syncSource(account);
  }, [account]);
}
