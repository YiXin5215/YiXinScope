import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  api,
  onSessionError,
  onSessionSnapshot,
  onSessionState,
  onSessionStopped,
  onTradingError,
  onTradingSnapshot,
  onTradingStopped,
} from "../api";
import { BacktestForm, defaultForm, toSessionRequest, type BacktestFormState } from "../BacktestForm";
import {
  AccountStrip,
  DepthPanel,
  TradesTable,
  GatewayStatus,
  OrdersTable,
  PositionsTable,
  QuoteHeader,
  TickTape,
  TradeTicket,
  type StopLevelsInput,
} from "../components/Trading";
import { IntradayChart, KLineChart } from "../components/Chart";
import { InstancesPanel } from "../components/InstancesPanel";
import { Splitter } from "../shared/components/Splitter";
import { WatchTable, type WatchRow } from "../components/Watchlist";
import { useDeskLayout } from "../shared/deskLayout";
import { errorText } from "../format";
import { Icon } from "../icons";
import { marketApi, selectPeriods, selectWatchCodes, selectWatchRows, useMarketSelector, type MarketState } from "../hooks/useMarketFeed";
import type {
  CancelScope,
  InstrumentSpec,
  LiveSnapshot,
  ManualOrder,
  MarketQuote,
  MarketView,
  MdTick,
  Position,
  StrategyInfo,
  StrategyInstanceSpec,
  SystemHealth,
  TradingSnapshot,
} from "../types";
import { Card, Empty, Field, Tabs } from "../ui";
import { periodLabel } from "../watchlist";

type Mode = "paper" | "ctp";
type BottomTab = "positions" | "orders" | "trades";
type SortKey = "default" | "chg-desc" | "chg-asc";

const MODE_TEXT: Record<Mode, string> = { paper: "模拟盘", ctp: "实盘 CTP" };
const DAY_MS = 86_400_000;

/** 事件归属与页面所选账户一致：`null` 表示主会话（模拟盘/未绑定账户）。 */
function sameAccount(selected: string | null | undefined, payload: string | null): boolean {
  return (selected ?? null) === (payload ?? null);
}

/** 把分钟线归入交易日：夜盘（20:00 之后）计入次一交易日。 */
function tradingDayKey(dt: string): number {
  const [date, time = "00:00"] = dt.split(" ");
  const [y, m, d] = date.split("-").map(Number);
  const ms = Date.UTC(y, m - 1, d);
  return time >= "20:00" ? ms + DAY_MS : ms;
}

/** 数组按元素比较：选择器返回新数组时内容不变则复用旧引用，无关 tick 不触发重渲染。 */
function sameStrings(a: string[], b: string[]): boolean {
  if (a === b) return true;
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i += 1) if (a[i] !== b[i]) return false;
  return true;
}

function sameRows(a: WatchRow[], b: WatchRow[]): boolean {
  if (a === b) return true;
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i += 1) if (a[i] !== b[i]) return false;
  return true;
}

/** 取合约最新报价：优先日线，缺失时退回任意周期的第一条。 */
function quoteSelector(instrument: string | null) {
  return (s: MarketState): MarketQuote | null => {
    if (!instrument) return null;
    let fallback: MarketQuote | null = null;
    for (const q of s.quotes) {
      if (q.instrument !== instrument) continue;
      if (q.period === "1d") return q;
      fallback ??= q;
    }
    return fallback;
  };
}

/** 当前合约的最新价：实时视图 → 盘口 → 概览报价。 */
function latestPrice(
  view: MarketView | null,
  depth: MdTick | null,
  quote: MarketQuote | null,
): number | null {
  return view?.last ?? depth?.last ?? quote?.last ?? null;
}

/** 自选表：单独订阅自选行，任意合约跳价只重绘制表格（行组件已 memo）。 */
function WatchTableLive({
  selectedCode,
  filter,
  sort,
  streaming,
}: {
  selectedCode: string | null;
  filter: string;
  sort: SortKey;
  streaming: boolean;
}) {
  const watchRows = useMarketSelector(selectWatchRows, sameRows);
  const rows = useMemo(() => {
    const kw = filter.trim().toLowerCase();
    const list = watchRows.filter((r) => !kw || r.instrument.toLowerCase().includes(kw));
    if (sort === "default") return list;
    return [...list].sort((a, b) => {
      const av = a.quote?.change_pct ?? Number.NEGATIVE_INFINITY;
      const bv = b.quote?.change_pct ?? Number.NEGATIVE_INFINITY;
      return sort === "chg-desc" ? bv - av : av - bv;
    });
  }, [watchRows, filter, sort]);
  return (
    <WatchTable
      rows={rows}
      selected={selectedCode}
      tickSizeOf={marketApi.tickSizeOf}
      streaming={streaming}
      onPick={marketApi.pick}
      onRemove={marketApi.removeWatch}
    />
  );
}

/** 报价头：只订阅当前合约的视图/盘口/概览报价。 */
function QuoteHeaderLive({ instrument }: { instrument: string | null }) {
  const view = useMarketSelector((s) => s.view);
  const depth = useMarketSelector((s) => s.depth);
  const quote = useMarketSelector(quoteSelector(instrument));
  const spec = instrument ? marketApi.specOf(instrument) : undefined;
  return (
    <QuoteHeader
      instrument={instrument}
      name={spec?.name ?? view?.name}
      last={latestPrice(view, depth, quote)}
      change={view?.change ?? depth?.change ?? null}
      changePct={view?.change_pct ?? depth?.change_pct ?? quote?.change_pct ?? null}
      tickSize={spec?.tick_size ?? view?.tick_size ?? 1}
      open={view?.open}
      prevClose={view?.prev_close}
      high={view?.high}
      low={view?.low}
      volume={view?.volume}
      openInterest={view?.open_interest}
    />
  );
}

/** K 线/分时图：订阅行情视图，页面壳层不再为每根 tick 重渲染。 */
function QuoteChartLive({
  selected,
  intraday,
  intradayBars,
  intradayView,
  intradayErr,
}: {
  selected: { instrument: string; period: string } | null;
  intraday: boolean;
  intradayBars: MarketView["bars"];
  intradayView: MarketView | null;
  intradayErr: string;
}) {
  const view = useMarketSelector((s) => s.view);
  const depth = useMarketSelector((s) => s.depth);
  const quote = useMarketSelector(quoteSelector(selected?.instrument ?? null));
  const loading = useMarketSelector((s) => s.loading);
  const spec = selected ? marketApi.specOf(selected.instrument) : undefined;
  return (
    <div className="quote-chart">
      {intraday ? (
        intradayBars.length > 0 ? (
          <IntradayChart
            bars={intradayBars}
            base={intradayView?.prev_close ?? view?.prev_close ?? null}
            last={latestPrice(view, depth, quote)}
            tickSize={intradayView?.tick_size || spec?.tick_size}
          />
        ) : (
          <Empty
            text={
              intradayErr
                ? intradayErr
                : selected
                  ? "暂无分时数据，可点击「订阅实时」接收 CTP 推送"
                  : "请选择或添加合约"
            }
          />
        )
      ) : selected && view && view.bars.length > 0 ? (
        <KLineChart
          key={`${selected.instrument}-${selected.period}`}
          bars={view.bars}
          tickSize={view.tick_size || spec?.tick_size}
        />
      ) : (
        <Empty
          text={
            loading
              ? "加载行情…"
              : selected
                ? "暂无本地行情，可点击「订阅实时」接收 CTP 推送"
                : "请选择或添加合约"
          }
        />
      )}
    </div>
  );
}

/** 盘口：只订阅当前合约的盘口与最新价。 */
function DepthPanelLive({
  instrument,
  onPick,
}: {
  instrument: string | null;
  onPick?: (price: number) => void;
}) {
  const depth = useMarketSelector((s) => s.depth);
  const view = useMarketSelector((s) => s.view);
  const quote = useMarketSelector(quoteSelector(instrument));
  const spec = instrument ? marketApi.specOf(instrument) : undefined;
  return (
    <DepthPanel
      tick={depth}
      last={latestPrice(view, depth, quote)}
      tickSize={spec?.tick_size ?? 1}
      onPick={onPick}
    />
  );
}

/** 下单面板：订阅当前合约的盘口与（期权）标的报价。 */
function TradeTicketLive({
  instrument,
  canTrade,
  running,
  positions,
  available,
  onSubmit,
  picked,
}: {
  instrument: string;
  canTrade: boolean;
  running: boolean;
  positions: Position[];
  available: number | null;
  onSubmit: (order: ManualOrder) => Promise<void> | void;
  picked: { value: number; nonce: number } | null;
}) {
  const depth = useMarketSelector((s) => s.depth);
  const view = useMarketSelector((s) => s.view);
  const quote = useMarketSelector(quoteSelector(instrument));
  const spec = marketApi.specOf(instrument);
  const underlying = spec?.option?.underlying ?? null;
  const underlyingQuote = useMarketSelector((s) =>
    underlying ? (s.quotes.find((q) => q.instrument === underlying) ?? null) : null,
  );
  // 期权的标的期货需在自选里才能拿到最新价；缺失时后端用行权价兜底。
  const underlyingPrice = spec?.option ? (underlyingQuote?.last ?? null) : null;
  return (
    <TradeTicket
      instrument={instrument}
      spec={spec}
      lastPrice={latestPrice(view, depth, quote)}
      underlyingPrice={underlyingPrice}
      bid={depth?.bid1}
      ask={depth?.ask1}
      canTrade={canTrade}
      running={running}
      positions={positions}
      available={available}
      onSubmit={onSubmit}
      hotkeys
      pickPrice={picked}
    />
  );
}

/** 成交明细：只订阅 tick 队列。 */
function TickTapeLive({ instrument }: { instrument: string | null }) {
  const ticks = useMarketSelector((s) => s.ticks);
  const spec = instrument ? marketApi.specOf(instrument) : undefined;
  return <TickTape ticks={ticks} tickSize={spec?.tick_size ?? 1} />;
}

/** 交易页：自选、K 线与盘口在上，下单与持仓委托在下。 */
export default function DeskPage({
  source,
  onPickSource,
  instruments,
  strategies,
}: {
  /** 右上角行情源；undefined 表示仅本地数据。 */
  source?: string;
  onPickSource?: () => void;
  instruments: InstrumentSpec[];
  strategies: StrategyInfo[];
}) {
  // 行情状态由模块级 store 维护：壳层只订阅选择/推送状态/自选清单等低频切片，
  // 报价、盘口、分时、成交明细与自选表由叶子组件各自订阅，单条 tick 不再重渲染整页。
  const selected = useMarketSelector((s) => s.selected);
  const feedError = useMarketSelector((s) => s.error);
  const live = useMarketSelector((s) => s.live);
  const liveMsg = useMarketSelector((s) => s.liveMsg);
  const mdLatencyMs = useMarketSelector((s) => s.mdLatencyMs);
  const mdTickAgeSecs = useMarketSelector((s) => s.mdTickAgeSecs);
  const mdStale = useMarketSelector((s) => s.mdStale);
  const updatedAt = useMarketSelector((s) => s.updatedAt);
  const watchCodes = useMarketSelector(selectWatchCodes, sameStrings);
  const periodList = useMarketSelector(selectPeriods, sameStrings);
  const periods = periodList.length > 0 ? periodList : ["1d"];

  const [snap, setSnap] = useState<LiveSnapshot | null>(null);
  const [running, setRunning] = useState(false);
  const [sessionMode, setSessionMode] = useState<Mode>("paper");
  const [gateway, setGateway] = useState<TradingSnapshot["gateway"]>(null);
  /** 行情源决定交易通道：有账户走 CTP 实盘，仅本地数据只允许模拟盘。 */
  const mode: Mode = source ? "ctp" : "paper";
  /** 多账户标识：`source` 就是右上角所选账户，空值表示主会话。 */
  const account = source || null;
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [note, setNote] = useState("");
  const [bottom, setBottom] = useState<BottomTab>("positions");
  const [picked, setPicked] = useState<{ value: number; nonce: number } | null>(null);
  const [interval, setIntervalMs] = useState(60);
  const [form, setForm] = useState<BacktestFormState>(() =>
    defaultForm("SHFE.rb2601", "1d", strategies),
  );
  const [sessionOpen, setSessionOpen] = useState(false);
  /** 已保存实例的合约：「通道与订阅」弹窗里展示自动订阅清单。 */
  const [savedSpecs, setSavedSpecs] = useState<StrategyInstanceSpec[]>([]);
  /** 已发出停止指令、会话仍在收尾：期间禁止再次启动，避免撞上「已有会话」拒绝。 */
  const [stopping, setStopping] = useState(false);
  const [draft, setDraft] = useState("");
  const [filter, setFilter] = useState("");
  const [sort, setSort] = useState<SortKey>("default");
  const [intraday, setIntraday] = useState(false);
  const [intradayView, setIntradayView] = useState<MarketView | null>(null);
  const [intradayErr, setIntradayErr] = useState("");
  /** 系统自检整体状态：交易台左下状态点，30 秒刷新。 */
  const [health, setHealth] = useState<SystemHealth | null>(null);
  // 算法单创建表单。
  const [algoKind, setAlgoKind] = useState<"twap" | "pov">("twap");
  const [algoQty, setAlgoQty] = useState(5);
  const [algoSlices, setAlgoSlices] = useState(5);
  const [algoInterval, setAlgoInterval] = useState(60);
  const [algoPct, setAlgoPct] = useState(0.2);
  const [algoSide, setAlgoSide] = useState<"long" | "short">("long");
  const [algoOffset, setAlgoOffset] = useState<"open" | "close">("open");
  const [algoBusy, setAlgoBusy] = useState(false);
  const deskRef = useRef<HTMLDivElement>(null);
  const desk = useDeskLayout(deskRef);

  useEffect(() => {
    let alive = true;
    const load = () => {
      api
        .systemHealth()
        .then((h) => {
          if (alive) setHealth(h);
        })
        .catch(() => undefined);
    };
    load();
    const timer = window.setInterval(load, 30_000);
    return () => {
      alive = false;
      window.clearInterval(timer);
    };
  }, []);

  // 打开通道与订阅弹窗时读取已保存实例：订阅清单 = 主合约 + 自选 + 实例合约。
  useEffect(() => {
    if (!sessionOpen) return;
    let alive = true;
    api
      .savedInstanceSpecs()
      .then((list) => {
        if (alive) setSavedSpecs(list);
      })
      .catch(() => {
        if (alive) setSavedSpecs([]);
      });
    return () => {
      alive = false;
    };
  }, [sessionOpen]);

  /** 自动订阅清单：主合约在前，自选与已保存实例按顺序去重，并保留首个来源。 */
  const subscribeItems = useMemo(() => {
    const out: { code: string; origin: string }[] = [];
    const push = (code: string, origin: string) => {
      const id = code.trim();
      if (id && !out.some((o) => o.code === id)) out.push({ code: id, origin });
    };
    push(form.instrument, "主合约");
    watchCodes.forEach((code) => push(code, "自选"));
    savedSpecs.forEach((spec) => spec.instruments.forEach((c) => push(c, `实例 ${spec.name}`)));
    return out;
  }, [form.instrument, watchCodes, savedSpecs]);

  // 未运行时，主合约/周期跟随当前图表选择，避免下单标的与图表不一致。
  useEffect(() => {
    if (running || !selected) return;
    setForm((f) =>
      f.instrument === selected.instrument && f.period === selected.period
        ? f
        : { ...f, instrument: selected.instrument, period: selected.period },
    );
  }, [running, selected?.instrument, selected?.period]);

  // 分时图单独拉取 1 分钟线，避免影响 K 线周期选择。
  useEffect(() => {
    if (!intraday || !selected) return;
    let alive = true;
    setIntradayView(null);
    setIntradayErr("");
    api
      .getMarket(selected.instrument, "1m", 1500)
      .then((data) => {
        if (!alive) return;
        setIntradayView(data);
        setIntradayErr("");
      })
      .catch((e) => {
        if (!alive) return;
        setIntradayView(null);
        setIntradayErr(errorText(e));
      });
    return () => {
      alive = false;
    };
  }, [intraday, selected?.instrument]);

  /** 只保留最近一个交易日的分钟线（夜盘归属次一交易日）。 */
  const intradayBars = useMemo(() => {
    const bars = intradayView?.bars ?? [];
    if (bars.length === 0) return [];
    const key = tradingDayKey(bars[bars.length - 1].dt);
    return bars.filter((b) => tradingDayKey(b.dt) === key);
  }, [intradayView]);

  const addDraft = async () => {
    if (!draft.trim()) return;
    await marketApi.addWatch(draft);
    setDraft("");
  };

  const refresh = useCallback(async () => {
    try {
      const s = await api.tradingSnapshot(account);
      setRunning(s.running);
      setSessionMode(s.mode);
      setSnap(s.live);
      setGateway(s.gateway);
    } catch {
      // 重量级快照可能因极端数值序列化失败：退回轻量轮询，至少保证运行态正确。
      // 否则界面会误显示「待启动」，「停止」被禁用，会话再也停不掉。
      const s = await api.tradingPoll(account);
      setRunning(s.running);
      setSessionMode(s.mode);
      setGateway(s.gateway);
    }
  }, [account]);

  /** 只对齐运行态与柜台快照（不动 live 快照，停止后仍可回看最后一帧）。 */
  const syncSession = useCallback(async () => {
    const s = await api.tradingPoll(account);
    setRunning(s.running);
    setSessionMode(s.mode);
    setGateway(s.gateway);
  }, [account]);

  useEffect(() => {
    let alive = true;
    let offs: (() => void)[] = [];
    void Promise.all([
      // 旧事件只代表主会话；选中具体账户时改用带账户标识的会话事件。
      onTradingSnapshot((s) => {
        if (!account) setSnap(s);
      }),
      onTradingStopped(() => {
        if (!account) {
          setRunning(false);
          setNote("交易会话已结束");
        }
      }),
      onTradingError((msg) => {
        if (!account) setError(msg);
      }),
      onSessionSnapshot((e) => {
        if (sameAccount(account, e.account)) setSnap(e.snapshot);
      }),
      onSessionState((e) => {
        if (!sameAccount(account, e.account)) return;
        setRunning(e.state !== "stopped" && e.state !== "failed");
      }),
      onSessionStopped((e) => {
        if (!sameAccount(account, e.account)) return;
        setRunning(false);
        setNote("交易会话已结束");
      }),
      onSessionError((e) => {
        if (sameAccount(account, e.account)) setError(e.message);
      }),
    ]).then((fns) => {
      if (alive) offs = fns;
      else fns.forEach((f) => f());
    });
    void refresh().catch(() => undefined);
    return () => {
      alive = false;
      offs.forEach((f) => f());
    };
  }, [account, refresh]);

  // 运行中每秒轻量兜底：柜台资金/连接状态不走事件，live 快照由事件推送，
  // 轮询只取会话状态与柜台快照，避免每秒全量序列化净值曲线与流水。
  useEffect(() => {
    if (!running) return;
    const timer = window.setInterval(() => {
      void api
        .tradingPoll(account)
        .then((s) => {
          setRunning(s.running);
          setSessionMode(s.mode);
          setGateway(s.gateway);
        })
        .catch(() => undefined);
    }, 1000);
    return () => window.clearInterval(timer);
  }, [running, account]);

  const isCtp = sessionMode === "ctp";
  const ctpReady = Boolean(gateway?.logged_in && gateway.settle_confirmed);

  // 启动提示是一次性写入的 state，不随快照变化；柜台就绪后必须改写它，
  // 否则整场会话都会挂着「等待登录与结算确认」，看起来像卡在结算。
  useEffect(() => {
    if (!isCtp || !running || !ctpReady) return;
    setNote((prev) =>
      prev.startsWith("CTP 会话已启动")
        ? `CTP 已登录并完成结算确认（交易日 ${gateway?.trading_day ?? "未知"}），可以报单`
        : prev,
    );
  }, [isCtp, running, ctpReady, gateway?.trading_day]);

  // 停止收尾期间会话仍在后端，但不再允许下单。
  const canTrade = running && !stopping && (!isCtp || ctpReady);
  const fromGateway = Boolean(isCtp && gateway?.logged_in);
  const accountView = fromGateway ? gateway?.account : snap?.account;
  const positions: Position[] = fromGateway ? (gateway?.positions ?? []) : (snap?.positions ?? []);
  const orders = fromGateway ? (gateway?.orders ?? []) : (snap?.orders ?? []);
  const trades = snap?.trades ?? [];

  const toPrice = (id: string, ticks: number | null) =>
    ticks === null ? null : ticks * (marketApi.specOf(id)?.tick_size ?? 1);

  const start = async () => {
    setBusy(true);
    setSessionOpen(false);
    setError("");
    setNote("");
    try {
      const req = toSessionRequest(
        form,
        watchCodes,
      );
      if (mode === "ctp") {
        setSnap(await api.startCtpTrading(req, account));
        setSessionMode("ctp");
        setNote(`CTP 会话已启动（${source}），等待柜台登录与结算确认…`);
      } else {
        setSnap(await api.startPaper(req, interval));
        setSessionMode("paper");
        setNote("模拟盘已启动：按 bar 回放，T+1 撮合");
      }
      setRunning(true);
      await refresh();
    } catch (e) {
      setError(errorText(e));
      // 被「已有会话」拒绝时立刻对齐运行态：让「停止」按钮可用，
      // 否则界面停在待启动、停止被禁用，用户无法自行解围。
      await syncSession().catch(() => undefined);
    } finally {
      setBusy(false);
    }
  };

  const stop = async () => {
    setBusy(true);
    setStopping(true);
    setError("");
    try {
      // 后端要等会话线程退出（含 CTP 登出）才返回，返回即代表可以重新启动。
      await api.stopTrading(account);
      await syncSession();
      setNote("交易会话已停止");
    } catch (e) {
      setError(errorText(e));
      // 停止超时也要重算状态：会话可能仍在跑，「停止」要保持可用。
      await syncSession().catch(() => undefined);
    } finally {
      setStopping(false);
      setBusy(false);
    }
  };

  /** 急停：撤掉全部活动委托并停止开仓，会话继续运行（便于继续盯盘）。 */
  const emergencyStop = async () => {
    if (!window.confirm("立即撤销全部活动委托并停止开仓？\n持仓不会被平掉，需要时请另行平仓。")) return;
    setBusy(true);
    setError("");
    try {
      setNote(await api.emergencyStop("交易台急停", account));
      await refresh();
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };

  const resumeTrading = async () => {
    setBusy(true);
    setError("");
    try {
      const ok = await api.resumeTrading(account);
      setNote(ok ? "已解除人工急停" : "当前没有可解除的人工急停");
      await refresh();
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };

  const submit = async (order: ManualOrder) => {
    setError("");
    setNote("");
    try {
      const id = await api.placeOrder(order, account);
      if (id === null) {
        await refresh();
        const s = await api.tradingSnapshot(account);
        setError(s.live?.last_reject ?? "委托已被风控拒绝");
      } else {
        setNote(`委托已提交：本地单号 ${id}`);
        await refresh();
      }
    } catch (e) {
      setError(errorText(e));
    }
  };

  const cancel = async (id: number) => {
    setError("");
    try {
      await api.cancelOrder(id, account);
      setNote(`已发送撤单：单号 ${id}`);
      await refresh();
    } catch (e) {
      setError(errorText(e));
    }
  };

  const createAlgo = async () => {
    if (!selected) {
      setError("请先选择合约");
      return;
    }
    if (algoQty <= 0) {
      setError("算法单总量必须大于 0");
      return;
    }
    setAlgoBusy(true);
    setError("");
    try {
      const id = await api.spawnAlgo({
        instrument: selected.instrument,
        side: algoSide,
        offset: algoOffset,
        total_qty: algoQty,
        kind:
          algoKind === "twap"
            ? { kind: "twap", slices: algoSlices, interval_secs: algoInterval }
            : { kind: "pov", participation_pct: algoPct },
      }, account);
      setNote(`算法单已创建：父单 #${id}`);
      await refresh();
    } catch (e) {
      setError(errorText(e));
    } finally {
      setAlgoBusy(false);
    }
  };

  const handleAlgo = async (id: number, action: "cancel" | "resume") => {
    setAlgoBusy(true);
    setError("");
    try {
      if (action === "cancel") await api.cancelAlgo(id, account);
      else await api.resumeAlgo(id, account);
      setNote(action === "cancel" ? `算法单 #${id} 已撤销` : `算法单 #${id} 已恢复`);
      await refresh();
    } catch (e) {
      setError(errorText(e));
    } finally {
      setAlgoBusy(false);
    }
  };

  /** 批量撤单：全撤 / 按合约 / 按勾选；只撤单，不停开仓（停开仓用急停）。 */
  const batchCancel = async (scope: CancelScope) => {
    setError("");
    try {
      const report = await api.cancelBatch(scope, account);
      setNote(
        `批量撤单：已提交 ${report.submitted} 笔${
          report.failed > 0 ? `，失败 ${report.failed} 笔` : ""
        }${report.throttled > 0 ? `，频控中止 ${report.throttled} 笔` : ""}${
          report.skipped > 0 ? `，未命中 ${report.skipped} 笔` : ""
        }${report.halted_by ? `（${report.halted_by}）` : ""}`,
      );
      await refresh();
    } catch (e) {
      setError(errorText(e));
    }
  };

  /** 改价：限价单撤单重发；条件单只改触发价。价传入单位为元。 */
  const modify = async (id: number, instrument: string, price: number) => {
    setError("");
    try {
      const newId = await api.modifyOrder(id, instrument, price, account);
      setNote(
        newId === null
          ? "改价被风控拒绝"
          : newId === id
            ? `条件单触发价已更新：单号 ${id}`
            : `改价已提交：原单 ${id} 已撤，新单号 ${newId}`,
      );
      await refresh();
    } catch (e) {
      setError(errorText(e));
    }
  };

  const closeOne = async (
    p: Position,
    qty: number,
    offset?: "close_today" | "close_yesterday",
  ) => {
    setError("");
    try {
      const report = await api.closePosition(p.instrument, p.side, qty, offset ?? null, null, account);
      setNote(
        report.rejected > 0
          ? `平仓提交 ${report.submitted.length} 笔，被拒 ${report.rejected} 笔：${report.reason ?? ""}`
          : `平仓已提交 ${report.submitted.length} 笔`,
      );
      await refresh();
    } catch (e) {
      setError(errorText(e));
    }
  };

  const reverseOne = async (p: Position, qty: number) => {
    setError("");
    try {
      await api.closePosition(p.instrument, p.side, qty, null, null, account);
      const id = await api.placeOrder({
        instrument: p.instrument,
        direction: p.side === "long" ? "sell" : "buy",
        offset: "open",
        qty,
        price: null,
        market: true,
        order_type: "market",
        stop_price: null,
        // 反手是账户级操作，不归属任何组合。
        combo: null,
      }, account);
      setNote(id === null ? "反手开仓被风控拒绝" : `反手已提交：单号 ${id}`);
      await refresh();
    } catch (e) {
      setError(errorText(e));
    }
  };

  const closeSide = async (side: "long" | "short") => {
    if (!window.confirm(`确认平掉全部${side === "long" ? "多" : "空"}头持仓？`)) return;
    setError("");
    try {
      const report = await api.closePosition(null, side, null, null, null, account);
      setNote(
        `平${side === "long" ? "多" : "空"}已提交 ${report.submitted.length} 笔${
          report.rejected > 0 ? `，被拒 ${report.rejected} 笔：${report.reason ?? ""}` : ""
        }`,
      );
      await refresh();
    } catch (e) {
      setError(errorText(e));
    }
  };

  const saveStop = async (p: Position, levels: StopLevelsInput) => {
    setError("");
    try {
      await api.setPositionStop(
        p.instrument,
        p.side,
        levels.stop_loss_ticks,
        levels.take_profit_ticks,
        levels.trailing_ticks,
        account,
      );
      setNote(
        levels.stop_loss_ticks || levels.take_profit_ticks || levels.trailing_ticks
          ? "止损止盈已更新"
          : "已清除该持仓的止损覆盖",
      );
      await refresh();
    } catch (e) {
      setError(errorText(e));
    }
  };

  const flattenAll = async () => {
    if (!window.confirm("确认平掉全部持仓？将按市价逐合约提交。")) return;
    setError("");
    try {
      const report = await api.closePosition(null, null, null, null, null, account);
      setNote(
        `全平已提交 ${report.submitted.length} 笔${
          report.rejected > 0 ? `，被拒 ${report.rejected} 笔：${report.reason ?? ""}` : ""
        }`,
      );
      await refresh();
    } catch (e) {
      setError(errorText(e));
    }
  };

  const lastPrices = snap?.last_prices ?? {};
  // 合约名称统一取行情数据模块的规格；缺规格时只显示代码。
  const formSpec = form.instrument ? marketApi.specOf(form.instrument) : undefined;
  const selectedSpec = selected ? marketApi.specOf(selected.instrument) : undefined;

  return (
    <div className="desk">
      <AccountStrip
        account={accountView}
        trades={snap?.trade_count}
        tradingDay={snap?.trading_day}
        halted={snap?.halted}
        haltReason={snap?.halt_reason}
        alerts={snap?.alerts}
        riskStats={snap?.risk_stats}
      />

      {(error || note || feedError) && (
        <div className={`desk-flash ${error || feedError ? "error" : "ok"}`}>
          <span>{error || feedError || note}</span>
          <button
            className="icon-btn"
            onClick={() => {
              setError("");
              setNote("");
              marketApi.setError("");
            }}
            aria-label="关闭提示"
          >
            <Icon name="close" size={13} />
          </button>
        </div>
      )}

      <div className="session-bar">
        <span className={`session-badge ${running ? "on" : ""}`}>
          {running
            ? `运行中 · ${MODE_TEXT[sessionMode]}`
            : stopping
              ? "停止中…"
              : `待启动 · ${MODE_TEXT[mode]}`}
        </span>
        {health && (
          <span
            className="session-meta"
            title={health.checks.map((c) => `${c.name}：${c.detail}`).join("\n")}
          >
            <span
              className={`tag ${health.overall === "error" ? "bad" : health.overall === "warn" ? "" : "ok"}`}
            >
              自检 {health.overall === "ok" ? "正常" : health.overall === "warn" ? "警告" : "错误"}
            </span>
          </span>
        )}
        {isCtp && <GatewayStatus health={gateway?.health} />}
        <span className="session-meta">
          标的 <b className="mono">{form.instrument || "-"}</b>
          {formSpec && <span className="muted small"> · {formSpec.name}</span>}
        </span>
        <span className="session-meta">
          周期 <b>{periodLabel(form.period)}</b>
        </span>
        <span className="session-meta">
          策略实例 <b>{snap?.strategy_instances.length ?? 0}</b>
        </span>
        {isCtp && running && !ctpReady && (
          <span className="session-hint">等待登录/结算确认，确认前仅可撤单</span>
        )}
        {snap?.halted && (
          <span className="session-hint danger-text" title={snap.halt_reason ?? ""}>
            已熔断：{snap.halt_reason ?? "暂停开仓"}
          </span>
        )}
        <span className="session-spacer" />
        <button
          className="danger small-btn"
          onClick={() => void emergencyStop()}
          disabled={busy || !running}
          title="撤销全部活动委托并停止开仓（不平仓）"
        >
          急停
        </button>
        {snap?.halted && (
          <button className="small-btn" onClick={() => void resumeTrading()} disabled={busy}>
            解除急停
          </button>
        )}
        <button
          className="ghost small-btn"
          onClick={() => setSessionOpen(true)}
          disabled={running}
          title={running ? "停止会话后可修改" : "编辑通道、订阅清单与回放参数"}
        >
          通道与订阅
        </button>
        {onPickSource && (
          <button className="ghost small-btn" onClick={onPickSource} disabled={running}>
            切换行情源
          </button>
        )}
        <button
          className="primary small-btn"
          onClick={() => void start()}
          disabled={busy || stopping || running}
          title={
            running
              ? "已有一个交易会话在运行，请先停止"
              : stopping
                ? "会话正在停止，请稍候"
                : "启动交易会话"
          }
        >
          启动会话
        </button>
        <button
          className="small-btn"
          onClick={() => void stop()}
          disabled={busy || stopping || !running}
        >
          {stopping ? "停止中…" : "停止"}
        </button>
      </div>

      <div className="trade-main" ref={deskRef} style={desk.style}>
        <div className="trade-watch">
          <Card
            dense
            flush
            title="自选行情"
            subtitle={`${watchCodes.length} 个合约 · ${updatedAt || "尚未刷新"}`}
            actions={
              <button className="icon-btn" title="刷新报价" onClick={() => void marketApi.refreshOverview()}>
                <Icon name="refresh" size={14} />
              </button>
            }
          >
            <form
              className="watch-add"
              onSubmit={(e) => {
                e.preventDefault();
                void addDraft();
              }}
            >
              <input
                value={draft}
                onChange={(e) => setDraft(e.target.value)}
                placeholder="添加合约，如 SHFE.rb2601"
                aria-label="添加自选合约"
              />
              <button type="submit" title="添加并订阅">
                <Icon name="plus" size={14} />
              </button>
            </form>
            <div className="watch-filter">
              <input
                value={filter}
                onChange={(e) => setFilter(e.target.value)}
                placeholder="筛选合约"
                aria-label="筛选合约"
              />
              <select value={sort} onChange={(e) => setSort(e.target.value as SortKey)} aria-label="排序">
                <option value="default">默认</option>
                <option value="chg-desc">涨幅优先</option>
                <option value="chg-asc">跌幅优先</option>
              </select>
            </div>
            <WatchTableLive
              selectedCode={selected?.instrument ?? null}
              filter={filter}
              sort={sort}
              streaming={live}
            />
          </Card>
        </div>

        <Card dense flush className="quote-card">
          <QuoteHeaderLive instrument={selected?.instrument ?? null} />

          <div className="quote-toolbar">
            <Tabs
              items={[
                { key: "intraday", label: "分时" },
                ...periods.map((p) => ({ key: p, label: periodLabel(p) })),
              ]}
              value={intraday ? "intraday" : (selected?.period ?? periods[0])}
              onChange={(p) => {
                if (p === "intraday") {
                  setIntraday(true);
                  return;
                }
                setIntraday(false);
                if (!selected) return;
                marketApi.setSelected({ instrument: selected.instrument, period: p });
              }}
            />
            <button
              className={`live-btn ${live ? "on" : ""}`}
              onClick={() => void marketApi.toggleLive()}
              disabled={!selected}
            >
              <span className={`live-dot ${live ? "on" : ""}`} />
              {live ? "实时推送中" : "订阅实时"}
            </button>
            {live && (
              <span
                className={`tag ${mdStale ? "bad" : ""}`}
                title="延迟 = 本地接收时刻 − tick 时间戳；右侧为距上一条 tick 的秒数"
              >
                {mdStale
                  ? `行情断流 ${mdTickAgeSecs ?? "?"}s`
                  : mdLatencyMs !== null
                    ? `延迟 ${mdLatencyMs}ms`
                    : "延迟 -"}
                {!mdStale && mdTickAgeSecs !== null ? ` · ${mdTickAgeSecs}s` : ""}
              </span>
            )}
          </div>

          {liveMsg && <div className="feed-msg">{liveMsg}</div>}

          <QuoteChartLive
            selected={selected}
            intraday={intraday}
            intradayBars={intradayBars}
            intradayView={intradayView}
            intradayErr={intradayErr}
          />
        </Card>

        <div className="trade-side">
          <Card
            title="盘口"
            subtitle="CTP 五档报价"
            dense
            actions={<span className="muted small">点击价格填入委托</span>}
          >
            <DepthPanelLive
              instrument={selected?.instrument ?? null}
              onPick={(p) => {
                setPicked({ value: p, nonce: Date.now() });
              }}
            />
          </Card>

          <Splitter
            orientation="horizontal"
            invert
            className="h-side"
            label="盘口与下单高度"
            value={desk.layout.ticket}
            bounds={desk.bounds.ticket}
            measure={desk.measure.ticket}
            onChange={(v) => desk.set("ticket", v)}
            onReset={() => desk.set("ticket", null)}
          />

          <Card title="下单" dense flush className="ticket-card">
            {selected ? (
              <TradeTicketLive
                instrument={selected.instrument}
                canTrade={canTrade}
                running={running && !stopping}
                positions={positions}
                available={accountView?.available ?? null}
                onSubmit={submit}
                picked={picked}
              />
            ) : (
              <Empty text="选择合约后下单" />
            )}
          </Card>
        </div>

        <div className="trade-tape">
          <Card title="成交明细" dense flush>
            <TickTapeLive instrument={selected?.instrument ?? null} />
          </Card>
        </div>

        <Card
          className="trade-table"
          dense
          flush
          title="持仓与委托"
          subtitle={`${positions.length} 持仓 · ${orders.length} 委托 · ${trades.length} 成交`}
          actions={
            <>
              <Tabs
                items={[
                  { key: "positions", label: `持仓 ${positions.length}` },
                  { key: "orders", label: `委托 ${orders.length}` },
                  { key: "trades", label: `成交 ${trades.length}` },
                ]}
                value={bottom}
                onChange={setBottom}
              />
              <button
                className="danger-ghost"
                onClick={() => void flattenAll()}
                disabled={!canTrade || positions.length === 0}
              >
                全部平仓
              </button>
            </>
          }
        >
          {bottom === "positions" && (
            <PositionsTable
              positions={positions}
              lastPrices={lastPrices}
              specOf={marketApi.specOf}
              canTrade={canTrade}
              stops={snap?.position_stops}
              orders={orders}
              account={accountView}
              onCloseQty={(p, qty, offset) => void closeOne(p, qty, offset)}
              onReverseQty={(p, qty) => void reverseOne(p, qty)}
              onSetStop={(p, levels) => void saveStop(p, levels)}
              onCloseSide={(side) => void closeSide(side)}
              onPick={marketApi.pick}
            />
          )}
          {bottom === "orders" && (
            <OrdersTable
              orders={orders}
              canTrade={canTrade}
              onCancel={(id) => void cancel(id)}
              onModify={(id, instrument, price) => void modify(id, instrument, price)}
              onBatchCancel={(scope) => void batchCancel(scope)}
              batchInstrument={selected?.instrument ?? null}
              toPrice={toPrice}
              specOf={marketApi.specOf}
            />
          )}
          {bottom === "trades" && (
            <TradesTable trades={trades} toPrice={toPrice} specOf={marketApi.specOf} />
          )}
        </Card>

        <Splitter
          orientation="vertical"
          className="v-watch"
          label="自选列宽度"
          value={desk.layout.watch}
          bounds={desk.bounds.watch}
          measure={desk.measure.watch}
          onChange={(v) => desk.set("watch", v)}
          onReset={() => desk.set("watch", null)}
        />
        <Splitter
          orientation="vertical"
          invert
          className="v-side"
          label="盘口列宽度"
          value={desk.layout.side}
          bounds={desk.bounds.side}
          measure={desk.measure.side}
          onChange={(v) => desk.set("side", v)}
          onReset={() => desk.set("side", null)}
        />
        <Splitter
          orientation="horizontal"
          invert
          className="h-main"
          label="下方成交与持仓高度"
          value={desk.layout.bottom}
          bounds={desk.bounds.bottom}
          measure={desk.measure.bottom}
          onChange={(v) => desk.set("bottom", v)}
          onReset={() => desk.set("bottom", null)}
        />
      </div>

      <Card
        dense
        collapsible
        storageKey="rt.desk.algoOpen"
        title="算法单"
        subtitle="TWAP / POV 本地拆单：父单本地维护，子单仍走风控与频控；被拒后父单挂起，可人工恢复"
      >
        <div className="row gap" style={{ alignItems: "flex-end", flexWrap: "wrap" }}>
          <Field label="合约">
            <span className="mono">{selected?.instrument ?? "-"}</span>
            {selectedSpec && <span className="muted small"> · {selectedSpec.name}</span>}
          </Field>
          <Field label="方向">
            <select value={algoSide} onChange={(e) => setAlgoSide(e.target.value as "long" | "short")}>
              <option value="long">买</option>
              <option value="short">卖</option>
            </select>
          </Field>
          <Field label="开平">
            <select value={algoOffset} onChange={(e) => setAlgoOffset(e.target.value as "open" | "close")}>
              <option value="open">开仓</option>
              <option value="close">平仓</option>
            </select>
          </Field>
          <Field label="总量">
            <input
              type="number"
              min={1}
              value={algoQty}
              onChange={(e) => setAlgoQty(Number(e.target.value))}
            />
          </Field>
          <Field label="类型">
            <select value={algoKind} onChange={(e) => setAlgoKind(e.target.value as "twap" | "pov")}>
              <option value="twap">TWAP</option>
              <option value="pov">POV</option>
            </select>
          </Field>
          {algoKind === "twap" ? (
            <>
              <Field label="切刀数">
                <input
                  type="number"
                  min={1}
                  value={algoSlices}
                  onChange={(e) => setAlgoSlices(Number(e.target.value))}
                />
              </Field>
              <Field label="间隔（秒）">
                <input
                  type="number"
                  min={1}
                  value={algoInterval}
                  onChange={(e) => setAlgoInterval(Number(e.target.value))}
                />
              </Field>
            </>
          ) : (
            <Field label="参与率" hint="对手档量 × 比例，至少 1 手">
              <input
                type="number"
                min={0.01}
                max={1}
                step={0.05}
                value={algoPct}
                onChange={(e) => setAlgoPct(Number(e.target.value))}
              />
            </Field>
          )}
          <button
            className="primary"
            disabled={algoBusy || !running || !canTrade || !selected}
            onClick={() => void createAlgo()}
          >
            {algoBusy ? "提交中…" : "创建算法单"}
          </button>
        </div>

        <div className="hr" />
        {(snap?.algos ?? []).length === 0 ? (
          <p className="muted small">当前没有算法单。</p>
        ) : (
          <div className="scroll" style={{ maxHeight: "25.6rem" }}>
            <table>
              <thead>
                <tr>
                  <th scope="col">父单</th>
                  <th scope="col">合约</th>
                  <th scope="col">类型</th>
                  <th scope="col">方向/开平</th>
                  <th scope="col">进度</th>
                  <th scope="col">均价</th>
                  <th scope="col">状态</th>
                  <th scope="col">操作</th>
                </tr>
              </thead>
              <tbody>
                {(snap?.algos ?? []).map((a) => {
                  const pct = a.total_qty > 0 ? (a.filled_qty / a.total_qty) * 100 : 0;
                  const kindText =
                    a.kind.kind === "twap"
                      ? `TWAP ${a.kind.slices} 刀 / ${a.kind.interval_secs}s`
                      : `POV ${(a.kind.participation_pct * 100).toFixed(0)}%`;
                  const statusText: Record<string, string> = {
                    active: "切片中",
                    halted: "已挂起",
                    completed: "已完成",
                    canceled: "已撤销",
                  };
                  return (
                    <tr key={a.id}>
                      <td className="mono">#{a.id}</td>
                      <td>
                        <span className="mono">{a.instrument}</span>
                        {marketApi.specOf(a.instrument) && (
                          <span className="muted small"> · {marketApi.specOf(a.instrument)!.name}</span>
                        )}
                      </td>
                      <td>{kindText}</td>
                      <td>
                        {a.side === "long" ? "买" : "卖"} / {a.offset === "open" ? "开" : "平"}
                      </td>
                      <td>
                        {a.filled_qty}/{a.total_qty}
                        <span className="muted small">（{pct.toFixed(0)}% · {a.children} 子单）</span>
                      </td>
                      <td>{a.avg_fill_price?.toFixed(2) ?? "-"}</td>
                      <td title={a.done_reason ?? ""}>{statusText[a.status] ?? a.status}</td>
                      <td>
                        <div className="row gap">
                          {a.status === "halted" && (
                            <button className="link" disabled={algoBusy} onClick={() => void handleAlgo(a.id, "resume")}>
                              恢复
                            </button>
                          )}
                          {(a.status === "active" || a.status === "halted") && (
                            <button className="link" disabled={algoBusy} onClick={() => void handleAlgo(a.id, "cancel")}>
                              撤销
                            </button>
                          )}
                        </div>
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
        )}
      </Card>

      <Card
        dense
        collapsible
        storageKey="rt.desk.instancesOpen"
        title="策略实例"
        subtitle="每个策略独立参数与实时状态；改参数会按新参数重建实例"
      >
        <InstancesPanel
          account={account}
          running={running && !stopping}
          instances={snap?.strategy_instances ?? []}
          strategies={strategies}
          onChanged={() => void refresh().catch(() => undefined)}
        />
      </Card>

      {sessionOpen && (
        <div className="modal-mask" onClick={() => setSessionOpen(false)}>
          <div
            className="modal"
            role="dialog"
            aria-modal="true"
            aria-label="通道与订阅"
            onClick={(e) => e.stopPropagation()}
          >
            <div className="modal-title-row">
              <h2>通道与订阅</h2>
              <button className="icon-btn" onClick={() => setSessionOpen(false)} aria-label="关闭">
                <Icon name="close" size={15} />
              </button>
            </div>
            <BacktestForm
              value={form}
              onChange={setForm}
              instruments={instruments}
              strategies={strategies}
              mode="session"
              channel={mode}
            />
            <div className="session-subscribe">
              <span className="muted small">
                订阅清单 · {subscribeItems.length} 个合约（启动时自动汇总，不可手填）
              </span>
              <div className="subscribe-chips">
                {subscribeItems.map((item) => (
                  <span className="tag" key={item.code} title={`来源：${item.origin}`}>
                    <span className="mono">{item.code}</span>
                    {marketApi.specOf(item.code) && (
                      <span className="muted small"> · {marketApi.specOf(item.code)!.name}</span>
                    )}
                    <span className="muted small"> · {item.origin}</span>
                  </span>
                ))}
              </div>
              <span className="muted small">
                {mode === "ctp"
                  ? "逐条下发 CTP 行情订阅，主力连续代码自动跳过；策略实例的合约必须在本清单内。"
                  : "按上方周期与区间回放，缺数据集的合约自动跳过；策略实例的合约必须在本清单内。"}
              </span>
            </div>
            {mode === "paper" && (
              <Field label="回放间隔" hint="毫秒 / 根">
                <input
                  type="number"
                  min={1}
                  value={interval}
                  onChange={(e) => setIntervalMs(Number(e.target.value))}
                />
              </Field>
            )}
            <p className="muted small">
              通道与订阅清单在启动时一次性生效，修改需先停止会话；策略与参数可随时在下方「策略实例」调整。
            </p>
            <div className="row gap">
              <button
                className="primary"
                onClick={() => void start()}
                disabled={busy || stopping || running}
              >
                启动会话
              </button>
              <button onClick={() => setSessionOpen(false)}>关闭</button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
