import {
  memo,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type PointerEvent as ReactPointerEvent,
  type ReactNode,
} from "react";
import type { MarketBar } from "../types";
import { Empty } from "../ui";
import { priceDigits } from "../watchlist";
import {
  DEFAULT_INDICATOR_PARAMS,
  atr,
  bollinger,
  cloneIndicatorParams,
  donchian,
  ema,
  kdj,
  loadIndicatorSettings,
  macd,
  rsi,
  saveIndicatorSettings,
  sma,
  supportResistance,
  type IndicatorParams,
  type MainOverlay,
  type SRLevel,
  type Series,
  type SubIndicator,
} from "../indicators";

const clamp = (v: number, lo: number, hi: number) => Math.min(hi, Math.max(lo, v));

/** 主图叠加指标文案。 */
const OVERLAY_TEXT: Record<MainOverlay, string> = {
  ma: "MA",
  ema: "EMA",
  boll: "BOLL",
  channel: "通道",
  sr: "支撑阻力",
};

/** 副图指标文案。 */
const SUB_TEXT: Record<SubIndicator, string> = {
  none: "无副图",
  macd: "MACD",
  kdj: "KDJ",
  rsi: "RSI",
  atr: "ATR",
};

/** 主图线条配色：与主题变量互补，深浅色下都可辨识。 */
const MA_COLORS = ["var(--ma5)", "var(--ma20)", "var(--ma60)", "#f472b6", "#34d399", "#fb923c"];
const EMA_COLORS = ["#f59e0b", "#22d3ee"];
const BOLL_COLOR = "#a78bfa";
const CHANNEL_COLOR = "#94a3b8";
const KDJ_COLORS = ["#e9b949", "#4f9cff", "#f472b6"];
const SUB_COLOR = "var(--accent-2)";

const shortDt = (dt: string) => (dt.length > 10 ? dt.slice(5, 16) : dt.slice(5));

/** 顶部指标控制条高度（像素），SVG 高度需让出这一段。 */
const CHROME_H = 32;

const finite = (v: number | null | undefined): v is number =>
  typeof v === "number" && Number.isFinite(v);

/** 副图序列的带标签联合，避免在渲染分支里做字符串嗅探。 */
type SubSeries =
  | { kind: "macd"; dif: Series; dea: Series; hist: Series }
  | { kind: "kdj"; k: Series; d: Series; j: Series }
  | { kind: "rsi"; rsi: Series }
  | { kind: "atr"; atr: Series }
  | null;

/** 可视窗口内的数值极值，忽略 null/NaN。 */
function extent(values: readonly (number | null)[]): [number, number] {
  let lo = Number.POSITIVE_INFINITY;
  let hi = Number.NEGATIVE_INFINITY;
  for (const v of values) {
    if (!finite(v)) continue;
    if (v < lo) lo = v;
    if (v > hi) hi = v;
  }
  if (!Number.isFinite(lo) || !Number.isFinite(hi)) return [0, 1];
  return lo === hi ? [lo - 1, hi + 1] : [lo, hi];
}

/**
 * 单根 K 线（影线 + 实体 + 成交量柱）。
 * 除 `bar` 外的 props 全为原始值：实时 tick 只替换尾根的 bar 引用，
 * 历史 K 线 memo 命中后直接跳过，整棵 SVG 子树不再随 tick 重建。
 */
const Candle = memo(function Candle({
  bar,
  cx,
  bodyW,
  max,
  span,
  padTop,
  priceH,
  volTop,
  volH,
  volMax,
  showVolume,
}: {
  bar: MarketBar;
  cx: number;
  bodyW: number;
  max: number;
  span: number;
  padTop: number;
  priceH: number;
  volTop: number;
  volH: number;
  volMax: number;
  showVolume: boolean;
}) {
  const y = (p: number) => padTop + ((max - p) / span) * priceH;
  const volY = (v: number) => volTop + volH - (v / volMax) * volH;
  const color = bar.close >= bar.open ? "var(--up-color)" : "var(--down-color)";
  const top = y(Math.max(bar.open, bar.close));
  const bottom = y(Math.min(bar.open, bar.close));
  return (
    <g>
      <line x1={cx} x2={cx} y1={y(bar.high)} y2={y(bar.low)} stroke={color} strokeWidth={1} />
      <rect x={cx - bodyW / 2} y={top} width={bodyW} height={Math.max(bottom - top, 1)} fill={color} />
      {showVolume && (
        <rect
          x={cx - bodyW / 2}
          y={volY(bar.volume)}
          width={bodyW}
          height={Math.max(volY(0) - volY(bar.volume), 1)}
          fill={color}
          opacity={0.5}
        />
      )}
    </g>
  );
});

function NumberField({
  label,
  value,
  onChange,
  min = 1,
  step = 1,
}: {
  label: string;
  value: number;
  onChange: (v: number) => void;
  min?: number;
  step?: number;
}) {
  return (
    <label className="ind-field">
      <span>{label}</span>
      <input
        type="number"
        min={min}
        step={step}
        value={value}
        onChange={(e) => {
          const n = Number(e.target.value);
          if (Number.isFinite(n)) onChange(n);
        }}
      />
    </label>
  );
}

const intAtLeast = (v: number, min = 1) => Math.max(min, Math.floor(Number.isFinite(v) ? v : min));
const realAtLeast = (v: number, min: number) =>
  Number.isFinite(v) ? Math.max(min, v) : min;

/** 指标参数面板：只负责编辑参数，计算与渲染由主组件统一处理。 */
function IndicatorSettings({
  params,
  indicator,
  onChange,
  onClose,
  onReset,
}: {
  params: IndicatorParams;
  indicator: SubIndicator;
  onChange: (next: IndicatorParams) => void;
  onClose: () => void;
  onReset: () => void;
}) {
  const patch = (next: Partial<IndicatorParams>) => onChange({ ...params, ...next });
  return (
    <div className="ind-settings" role="dialog" aria-label="指标参数">
      <div className="ind-settings-head">
        <strong>指标参数</strong>
        <button type="button" title="关闭" onClick={onClose}>
          ×
        </button>
      </div>
      <div className="ind-settings-body">
        <div className="ind-settings-group">
          <div className="ind-settings-title">主图</div>
          <div className="ind-settings-grid">
            {[0, 1, 2].map((i) => (
              <NumberField
                key={`ma${i}`}
                label={`MA${i + 1}`}
                value={params.ma[i]}
                onChange={(v) => {
                  const next = [...params.ma] as [number, number, number];
                  next[i] = intAtLeast(v);
                  patch({ ma: next });
                }}
              />
            ))}
            {[0, 1].map((i) => (
              <NumberField
                key={`ema${i}`}
                label={`EMA${i + 1}`}
                value={params.ema[i]}
                onChange={(v) => {
                  const next = [...params.ema] as [number, number];
                  next[i] = intAtLeast(v);
                  patch({ ema: next });
                }}
              />
            ))}
            <NumberField
              label="BOLL 周期"
              value={params.boll.period}
              onChange={(v) => patch({ boll: { ...params.boll, period: intAtLeast(v) } })}
            />
            <NumberField
              label="BOLL 倍数"
              value={params.boll.mult}
              min={0.1}
              step={0.1}
              onChange={(v) =>
                patch({ boll: { ...params.boll, mult: realAtLeast(v, 0.1) } })
              }
            />
            <NumberField
              label="通道周期"
              value={params.channel.period}
              onChange={(v) => patch({ channel: { period: intAtLeast(v) } })}
            />
            <NumberField
              label="支撑阻力窗口"
              value={params.sr.lookback}
              onChange={(v) =>
                patch({ sr: { ...params.sr, lookback: intAtLeast(v, 5) } })
              }
            />
            <NumberField
              label="支撑阻力强度"
              value={params.sr.pivot}
              onChange={(v) => patch({ sr: { ...params.sr, pivot: intAtLeast(v) } })}
            />
            <NumberField
              label="价位容差 %"
              value={Number((params.sr.tolerancePct * 100).toFixed(2))}
              min={0.01}
              step={0.1}
              onChange={(v) =>
                patch({ sr: { ...params.sr, tolerancePct: realAtLeast(v, 0.01) / 100 } })
              }
            />
            <NumberField
              label="最多价位数"
              value={params.sr.maxLevels}
              onChange={(v) => patch({ sr: { ...params.sr, maxLevels: intAtLeast(v) } })}
            />
          </div>
        </div>

        <div className="ind-settings-group">
          <div className="ind-settings-title">成交量</div>
          <div className="ind-settings-grid">
            <NumberField
              label="均量周期"
              value={params.volMa}
              onChange={(v) => patch({ volMa: intAtLeast(v) })}
            />
          </div>
        </div>

        <div className="ind-settings-group">
          <div className="ind-settings-title">副图 · {SUB_TEXT[indicator]}</div>
          {indicator === "macd" && (
            <div className="ind-settings-grid">
              <NumberField
                label="快线"
                value={params.macd.fast}
                onChange={(v) => patch({ macd: { ...params.macd, fast: intAtLeast(v) } })}
              />
              <NumberField
                label="慢线"
                value={params.macd.slow}
                onChange={(v) => patch({ macd: { ...params.macd, slow: intAtLeast(v) } })}
              />
              <NumberField
                label="信号线"
                value={params.macd.signal}
                onChange={(v) => patch({ macd: { ...params.macd, signal: intAtLeast(v) } })}
              />
            </div>
          )}
          {indicator === "kdj" && (
            <div className="ind-settings-grid">
              <NumberField
                label="RSV 周期"
                value={params.kdj.period}
                onChange={(v) => patch({ kdj: { ...params.kdj, period: intAtLeast(v) } })}
              />
              <NumberField
                label="K 平滑"
                value={params.kdj.k}
                onChange={(v) => patch({ kdj: { ...params.kdj, k: intAtLeast(v) } })}
              />
              <NumberField
                label="D 平滑"
                value={params.kdj.d}
                onChange={(v) => patch({ kdj: { ...params.kdj, d: intAtLeast(v) } })}
              />
            </div>
          )}
          {indicator === "rsi" && (
            <div className="ind-settings-grid">
              <NumberField
                label="周期"
                value={params.rsi.period}
                onChange={(v) => patch({ rsi: { period: intAtLeast(v) } })}
              />
            </div>
          )}
          {indicator === "atr" && (
            <div className="ind-settings-grid">
              <NumberField
                label="周期"
                value={params.atr.period}
                onChange={(v) => patch({ atr: { period: intAtLeast(v) } })}
              />
            </div>
          )}
          {indicator === "none" && <div className="ind-settings-tip">选择副图指标后可调整参数</div>}
        </div>
      </div>
      <div className="ind-settings-foot">
        <button type="button" onClick={onReset}>
          恢复默认
        </button>
        <button type="button" className="primary" onClick={onClose}>
          完成
        </button>
      </div>
    </div>
  );
}

/**
 * 高精度 K 线：纯 SVG 绘制，支持滚轮缩放、拖拽平移、十字线、OHLC 悬浮明细。
 * 主图叠加 MA/EMA/BOLL/唐奇安通道/支撑阻力，副图支持 MACD/KDJ/RSI/ATR，
 * 所有指标均可在工具栏显隐切换并自定义参数。不引入图表库，避免打包体积与交互延迟。
 */
export function KLineChart({
  bars,
  tickSize,
  className = "",
}: {
  bars: MarketBar[];
  tickSize?: number;
  className?: string;
}) {
  const wrapRef = useRef<HTMLDivElement>(null);
  const svgRef = useRef<SVGSVGElement>(null);
  const dragRef = useRef<{ x: number; end: number; step: number } | null>(null);
  const prevLenRef = useRef(bars.length);

  const len = bars.length;
  const [count, setCount] = useState(() => Math.min(120, Math.max(len, 1)));
  const [end, setEnd] = useState(len);
  const [hover, setHover] = useState<number | null>(null);
  const [cursorY, setCursorY] = useState<number | null>(null);
  const [size, setSize] = useState({ w: 900, h: 420 });
  // 指标设置（参数/显隐/副图选择）持久化到 localStorage：切换合约、周期或重启后保留。
  const [saved] = useState(loadIndicatorSettings);
  const [indicator, setIndicator] = useState<SubIndicator>(saved.indicator);
  const [overlays, setOverlays] = useState<Record<MainOverlay, boolean>>(saved.overlays);
  const [showVolume, setShowVolume] = useState(saved.showVolume);
  const [params, setParams] = useState<IndicatorParams>(saved.params);
  const [showSettings, setShowSettings] = useState(false);

  useEffect(() => {
    saveIndicatorSettings({ params, overlays, showVolume, indicator });
  }, [params, overlays, showVolume, indicator]);

  const digits = priceDigits(tickSize);

  // 换合约/加载更多时把窗口夹回数据范围；实时推送只更新最后一根，不打断用户缩放。
  useEffect(() => {
    const prev = prevLenRef.current;
    prevLenRef.current = len;
    if (len === 0) return;
    setEnd((cur) => (prev === 0 || cur >= prev ? len : clamp(cur, 1, len)));
    setCount((cur) => clamp(Math.min(cur, len), Math.min(20, len), len));
  }, [len]);

  useEffect(() => {
    const el = wrapRef.current;
    if (!el) return;
    const measure = () => {
      const rect = el.getBoundingClientRect();
      setSize({ w: Math.max(320, Math.round(rect.width)), h: Math.max(240, Math.round(rect.height)) });
    };
    measure();
    const ro = new ResizeObserver(measure);
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  // 指标基于全量 bars 计算一次，按可视窗口切片；实时 tick 只会让 memo 重算一次。
  const closes = useMemo(() => bars.map((b) => b.close), [bars]);
  const highs = useMemo(() => bars.map((b) => b.high), [bars]);
  const lows = useMemo(() => bars.map((b) => b.low), [bars]);
  const volumes = useMemo(() => bars.map((b) => b.volume), [bars]);

  const maSeries = useMemo(
    () => (overlays.ma ? params.ma.map((p) => sma(closes, p)) : []),
    [closes, overlays.ma, params.ma],
  );
  const emaSeries = useMemo(
    () => (overlays.ema ? params.ema.map((p) => ema(closes, p)) : []),
    [closes, overlays.ema, params.ema],
  );
  const bollSeries = useMemo(
    () =>
      overlays.boll
        ? bollinger(closes, params.boll.period, params.boll.mult)
        : null,
    [closes, overlays.boll, params.boll],
  );
  const channelSeries = useMemo(
    () =>
      overlays.channel ? donchian(highs, lows, params.channel.period) : null,
    [highs, lows, overlays.channel, params.channel],
  );
  const srLevels = useMemo<SRLevel[]>(
    () => (overlays.sr ? supportResistance(bars, params.sr) : []),
    [bars, overlays.sr, params.sr],
  );
  const volMaSeries = useMemo(
    () => (showVolume ? sma(volumes, params.volMa) : null),
    [showVolume, volumes, params.volMa],
  );
  const subSeries = useMemo<SubSeries>(() => {
    if (indicator === "macd") {
      const r = macd(closes, params.macd.fast, params.macd.slow, params.macd.signal);
      return { kind: "macd", ...r };
    }
    if (indicator === "kdj") {
      const r = kdj(bars, params.kdj.period, params.kdj.k, params.kdj.d);
      return { kind: "kdj", ...r };
    }
    if (indicator === "rsi") return { kind: "rsi", rsi: rsi(closes, params.rsi.period) };
    if (indicator === "atr") return { kind: "atr", atr: atr(bars, params.atr.period) };
    return null;
  }, [indicator, closes, bars, params.macd, params.kdj, params.rsi, params.atr]);

  const start = clamp(end - count, 0, Math.max(len - 1, 0));
  const view = bars.slice(start, start + count);

  const zoomAt = useCallback(
    (factor: number, ratio = 1) => {
      if (len === 0) return;
      const minCount = Math.min(20, len);
      const nextCount = clamp(Math.round(count * factor), minCount, len);
      const anchor = start + ratio * count;
      const nextStart = clamp(Math.round(anchor - ratio * nextCount), 0, Math.max(len - nextCount, 0));
      setCount(nextCount);
      setEnd(nextStart + nextCount);
      setHover(null);
    },
    [count, len, start],
  );

  // 滚轮缩放：React 的 onWheel 是 passive，这里挂原生监听以阻止页面滚动。
  useEffect(() => {
    const el = svgRef.current;
    if (!el) return;
    const onWheel = (ev: WheelEvent) => {
      if (len === 0) return;
      ev.preventDefault();
      const rect = el.getBoundingClientRect();
      const padLeft = 10;
      const plotW = Math.max(size.w - padLeft - 64, 1);
      const ratio = clamp((ev.clientX - rect.left - padLeft) / plotW, 0, 1);
      zoomAt(ev.deltaY > 0 ? 1.22 : 0.82, ratio);
    };
    el.addEventListener("wheel", onWheel, { passive: false });
    return () => el.removeEventListener("wheel", onWheel);
  }, [len, size.w, zoomAt]);

  if (len === 0) return <Empty text="没有可绘制的行情" />;

  const W = size.w;
  const H = Math.max(200, size.h - CHROME_H);
  const padLeft = 10;
  const padRight = 64;
  const padTop = 12;
  const padBottom = 22;
  const gap = 12;
  const volH = showVolume ? Math.max(48, Math.round(H * 0.18)) : 0;
  const plotW = Math.max(W - padLeft - padRight, 1);
  // 副图固定占 20% 高度（最少 56px）；选“无副图”时不改变现有布局。
  const indH = indicator === "none" ? 0 : Math.max(56, Math.round(H * 0.2));
  const priceH = Math.max(
    H - padTop - padBottom - (showVolume ? volH + gap : 0) - (indH > 0 ? indH + gap : 0),
    40,
  );

  // 单次遍历取极值，避免每笔 tick 都为 view 分配三个中间数组。
  let rawMin = Number.POSITIVE_INFINITY;
  let rawMax = Number.NEGATIVE_INFINITY;
  let volMax = 1;
  for (const b of view) {
    if (b.low < rawMin) rawMin = b.low;
    if (b.high > rawMax) rawMax = b.high;
    if (b.volume > volMax) volMax = b.volume;
  }
  // 主图叠加指标可能超出 K 线高低点（如 BOLL/通道），需并入价格轴范围。
  const includeSeries = (series: Series | null | undefined) => {
    if (!series) return;
    const stop = Math.min(start + count, series.length);
    for (let i = start; i < stop; i += 1) {
      const v = series[i];
      if (!finite(v)) continue;
      if (v < rawMin) rawMin = v;
      if (v > rawMax) rawMax = v;
    }
  };
  if (overlays.ma) maSeries.forEach(includeSeries);
  if (overlays.ema) emaSeries.forEach(includeSeries);
  if (bollSeries) {
    includeSeries(bollSeries.upper);
    includeSeries(bollSeries.lower);
  }
  if (channelSeries) {
    includeSeries(channelSeries.upper);
    includeSeries(channelSeries.lower);
  }
  if (!Number.isFinite(rawMin) || !Number.isFinite(rawMax)) {
    rawMin = 0;
    rawMax = 1;
  }
  const rawSpan = rawMax - rawMin || Math.max(rawMax * 0.01, 1);
  const min = rawMin - rawSpan * 0.06;
  const max = rawMax + rawSpan * 0.06;
  const span = max - min;
  const step = plotW / Math.max(view.length, 1);
  const bodyW = clamp(step * 0.62, 1, 14);

  const y = (p: number) => padTop + ((max - p) / span) * priceH;
  const cx = (i: number) => padLeft + (i + 0.5) * step;
  const volTop = padTop + priceH + gap;
  const indTop = (showVolume ? volTop + volH : padTop + priceH) + gap;
  const volY = (v: number) => volTop + volH - (v / volMax) * volH;

  const fmtPrice = (v: number | null | undefined) => (finite(v) ? v.toFixed(digits) : "-");
  const fmt2 = (v: number | null | undefined) => (finite(v) ? v.toFixed(2) : "-");

  const seriesPath = (vals: readonly (number | null)[], toY: (v: number) => number) => {
    let d = "";
    let pen = false;
    for (let i = 0; i < vals.length; i += 1) {
      const v = vals[i];
      if (!finite(v)) {
        pen = false;
        continue;
      }
      d += `${pen ? "L" : "M"}${cx(i).toFixed(2)},${toY(v).toFixed(2)}`;
      pen = true;
    }
    return d;
  };
  const priceLine = (vals: readonly (number | null)[]) => seriesPath(vals.slice(start, start + count), y);

  const grid = Array.from({ length: 5 }, (_, i) => max - (span * i) / 4);
  const labelCount = 5;
  const labelIdx = [...new Set(Array.from({ length: labelCount }, (_, i) => Math.round(((view.length - 1) * i) / (labelCount - 1))))];

  const lastBar = bars[len - 1];
  const lastColor = lastBar.close >= lastBar.open ? "var(--up-color)" : "var(--down-color)";
  const lastY = y(lastBar.close);

  const hovered = hover === null ? null : view[hover];
  const legendBar = hovered ?? lastBar;
  const legendIndex = hovered ? start + (hover ?? 0) : len - 1;
  const up = legendBar.close >= legendBar.open;
  const at = (series: Series | null | undefined) =>
    finite(series?.[legendIndex]) ? (series[legendIndex] as number) : null;

  const overlayLegend: Array<{ key: string; label: string; value: string; color: string }> = [];
  if (overlays.ma) {
    params.ma.forEach((period, i) => {
      overlayLegend.push({
        key: `ma${i}`,
        label: `MA${period}`,
        value: fmtPrice(at(maSeries[i])),
        color: MA_COLORS[i % MA_COLORS.length],
      });
    });
  }
  if (overlays.ema) {
    params.ema.forEach((period, i) => {
      overlayLegend.push({
        key: `ema${i}`,
        label: `EMA${period}`,
        value: fmtPrice(at(emaSeries[i])),
        color: EMA_COLORS[i % EMA_COLORS.length],
      });
    });
  }
  if (overlays.boll && bollSeries) {
    overlayLegend.push(
      { key: "bollU", label: "BOLL上", value: fmtPrice(at(bollSeries.upper)), color: BOLL_COLOR },
      { key: "bollM", label: "BOLL中", value: fmtPrice(at(bollSeries.mid)), color: BOLL_COLOR },
      { key: "bollL", label: "BOLL下", value: fmtPrice(at(bollSeries.lower)), color: BOLL_COLOR },
    );
  }
  if (overlays.channel && channelSeries) {
    overlayLegend.push(
      { key: "chU", label: "通道上", value: fmtPrice(at(channelSeries.upper)), color: CHANNEL_COLOR },
      { key: "chL", label: "通道下", value: fmtPrice(at(channelSeries.lower)), color: CHANNEL_COLOR },
    );
  }

  const onPointerDown = (ev: ReactPointerEvent<SVGSVGElement>) => {
    ev.currentTarget.setPointerCapture(ev.pointerId);
    dragRef.current = { x: ev.clientX, end, step };
  };

  const onPointerMove = (ev: ReactPointerEvent<SVGSVGElement>) => {
    const rect = ev.currentTarget.getBoundingClientRect();
    const mx = ev.clientX - rect.left;
    const my = clamp(ev.clientY - rect.top, padTop, padTop + priceH);

    if (dragRef.current) {
      const drag = dragRef.current;
      const moved = Math.round((drag.x - ev.clientX) / Math.max(drag.step, 1));
      if (moved !== 0) {
        setEnd(clamp(drag.end + moved, count, len));
        setHover(null);
        return;
      }
    }

    const i = Math.floor((mx - padLeft) / step);
    setHover(i >= 0 && i < view.length ? i : null);
    setCursorY(my);
  };

  const endDrag = () => {
    dragRef.current = null;
  };

  // 副图：统一在这里算好可视窗口内的序列与刻度，渲染区只贴图形。
  let indNode: ReactNode = null;
  const subLegend: Array<{ label: string; value: string; color: string }> = [];
  let subTitle = "";
  if (subSeries && indH > 0) {
    if (subSeries.kind === "macd") {
      const dif = subSeries.dif.slice(start, start + count);
      const dea = subSeries.dea.slice(start, start + count);
      const hist = subSeries.hist.slice(start, start + count);
      const [lo, hi] = extent([...dif, ...dea, ...hist, 0]);
      const pad = (hi - lo) * 0.08 || 1;
      const top = hi + pad;
      const bot = lo - pad;
      const iy = (v: number) => indTop + ((top - v) / (top - bot)) * indH;
      const zero = iy(0);
      subTitle = `MACD(${params.macd.fast},${params.macd.slow},${params.macd.signal})`;
      subLegend.push(
        { label: "DIF", value: fmt2(subSeries.dif[legendIndex]), color: SUB_COLOR },
        { label: "DEA", value: fmt2(subSeries.dea[legendIndex]), color: "var(--warn)" },
        { label: "MACD", value: fmt2(subSeries.hist[legendIndex]), color: "var(--muted)" },
      );
      indNode = (
        <g>
          <line x1={padLeft} x2={padLeft + plotW} y1={zero} y2={zero} stroke="var(--line)" strokeDasharray="2 4" />
          {hist.map((v, i) => {
            if (!finite(v)) return null;
            const y1 = iy(v);
            return (
              <rect
                key={i}
                x={cx(i) - bodyW / 2}
                y={Math.min(zero, y1)}
                width={bodyW}
                height={Math.max(Math.abs(y1 - zero), 1)}
                fill={v >= 0 ? "var(--up-color)" : "var(--down-color)"}
                opacity={0.5}
              />
            );
          })}
          <path d={seriesPath(dif, iy)} fill="none" stroke={SUB_COLOR} strokeWidth={1.1} />
          <path d={seriesPath(dea, iy)} fill="none" stroke="var(--warn)" strokeWidth={1.1} />
        </g>
      );
    } else if (subSeries.kind === "kdj") {
      const ks = subSeries.k.slice(start, start + count);
      const ds = subSeries.d.slice(start, start + count);
      const js = subSeries.j.slice(start, start + count);
      const [rawLo, rawHi] = extent([...ks, ...ds, ...js]);
      const lo = Math.min(rawLo, 0);
      const hi = Math.max(rawHi, 100);
      const pad = (hi - lo) * 0.06 || 1;
      const top = hi + pad;
      const bot = lo - pad;
      const iy = (v: number) => indTop + ((top - v) / (top - bot)) * indH;
      subTitle = `KDJ(${params.kdj.period},${params.kdj.k},${params.kdj.d})`;
      subLegend.push(
        { label: "K", value: fmt2(subSeries.k[legendIndex]), color: KDJ_COLORS[0] },
        { label: "D", value: fmt2(subSeries.d[legendIndex]), color: KDJ_COLORS[1] },
        { label: "J", value: fmt2(subSeries.j[legendIndex]), color: KDJ_COLORS[2] },
      );
      indNode = (
        <g>
          {[80, 20].map((lv) => (
            <line
              key={lv}
              x1={padLeft}
              x2={padLeft + plotW}
              y1={iy(lv)}
              y2={iy(lv)}
              stroke="var(--line)"
              strokeDasharray="2 4"
            />
          ))}
          <path d={seriesPath(ks, iy)} fill="none" stroke={KDJ_COLORS[0]} strokeWidth={1.1} />
          <path d={seriesPath(ds, iy)} fill="none" stroke={KDJ_COLORS[1]} strokeWidth={1.1} />
          <path d={seriesPath(js, iy)} fill="none" stroke={KDJ_COLORS[2]} strokeWidth={1} />
        </g>
      );
    } else if (subSeries.kind === "rsi") {
      const vals = subSeries.rsi.slice(start, start + count);
      const iy = (v: number) => indTop + ((100 - v) / 100) * indH;
      subTitle = `RSI(${params.rsi.period})`;
      subLegend.push({
        label: "RSI",
        value: fmt2(subSeries.rsi[legendIndex]),
        color: SUB_COLOR,
      });
      indNode = (
        <g>
          {[70, 30].map((lv) => (
            <line
              key={lv}
              x1={padLeft}
              x2={padLeft + plotW}
              y1={iy(lv)}
              y2={iy(lv)}
              stroke="var(--line)"
              strokeDasharray="2 4"
            />
          ))}
          <path d={seriesPath(vals, iy)} fill="none" stroke={SUB_COLOR} strokeWidth={1.2} />
        </g>
      );
    } else {
      const vals = subSeries.atr.slice(start, start + count);
      const [lo, hi] = extent(vals);
      const pad = (hi - lo) * 0.12 || 1;
      const top = hi + pad;
      const bot = Math.max(lo - pad, 0);
      const iy = (v: number) => indTop + ((top - v) / (top - bot || 1)) * indH;
      subTitle = `ATR(${params.atr.period})`;
      subLegend.push({
        label: "ATR",
        value: fmtPrice(subSeries.atr[legendIndex]),
        color: SUB_COLOR,
      });
      indNode = (
        <g>
          <path d={seriesPath(vals, iy)} fill="none" stroke={SUB_COLOR} strokeWidth={1.2} />
        </g>
      );
    }
  }

  const toggleOverlay = (key: MainOverlay) =>
    setOverlays((cur) => ({ ...cur, [key]: !cur[key] }));

  return (
    <div className={`kline ${className}`} ref={wrapRef}>
      <div className="kline-bar">
        <div className="kline-tools">
          <div className="kline-tool-group">
            {(Object.keys(OVERLAY_TEXT) as MainOverlay[]).map((key) => (
              <button
                key={key}
                className={overlays[key] ? "on" : ""}
                title={`显隐 ${OVERLAY_TEXT[key]}`}
                onClick={() => toggleOverlay(key)}
              >
                {OVERLAY_TEXT[key]}
              </button>
            ))}
          </div>
          <button
            className={showVolume ? "on" : ""}
            title="显隐成交量"
            onClick={() => setShowVolume((v) => !v)}
          >
            VOL
          </button>
          <select
            value={indicator}
            onChange={(e) => setIndicator(e.target.value as SubIndicator)}
            aria-label="副图指标"
            title="副图指标"
          >
            {(Object.keys(SUB_TEXT) as SubIndicator[]).map((k) => (
              <option key={k} value={k}>
                {SUB_TEXT[k]}
              </option>
            ))}
          </select>
          <button
            className={showSettings ? "on" : ""}
            title="指标参数"
            onClick={() => setShowSettings((v) => !v)}
          >
            参数
          </button>
          <button title="放大" onClick={() => zoomAt(0.75)}>＋</button>
          <button title="缩小" onClick={() => zoomAt(1.33)}>－</button>
          <button
            title="复位视图"
            onClick={() => {
              setCount(Math.min(120, len));
              setEnd(len);
              setHover(null);
            }}
          >
            复位
          </button>
          <span className="kline-hint">滚轮缩放 · 拖拽平移</span>
        </div>
      </div>

      <svg
        ref={svgRef}
        width={W}
        height={H}
        onPointerDown={onPointerDown}
        onPointerMove={onPointerMove}
        onPointerUp={endDrag}
        onPointerCancel={endDrag}
        onPointerLeave={() => {
          endDrag();
          setHover(null);
          setCursorY(null);
        }}
        onDoubleClick={() => {
          setCount(Math.min(120, len));
          setEnd(len);
          setHover(null);
        }}
        role="img"
        aria-label="K 线图"
      >
        {grid.map((p) => (
          <g key={p}>
            <line
              x1={padLeft}
              x2={padLeft + plotW}
              y1={y(p)}
              y2={y(p)}
              stroke="var(--line)"
              strokeDasharray="2 4"
            />
            <text className="chart-axis" x={padLeft + plotW + 8} y={y(p) + 3}>
              {p.toFixed(digits)}
            </text>
          </g>
        ))}

        {showVolume && (
          <>
            <line
              x1={padLeft}
              x2={padLeft + plotW}
              y1={volTop}
              y2={volTop}
              stroke="var(--line)"
            />
            <text className="chart-tip-label" x={padLeft + 2} y={volTop + 11}>
              VOL
            </text>
            <text className="chart-axis" x={padLeft + 34} y={volTop + 11}>
              MA{params.volMa} {fmtPrice(at(volMaSeries))}
            </text>
          </>
        )}

        {hover !== null && (
          <rect
            x={cx(hover) - step / 2}
            y={padTop}
            width={step}
            height={priceH + (showVolume ? gap + volH : 0)}
            fill="var(--hover-fill)"
          />
        )}

        {view.map((b, i) => (
          <Candle
            key={b.dt}
            bar={b}
            cx={cx(i)}
            bodyW={bodyW}
            max={max}
            span={span}
            padTop={padTop}
            priceH={priceH}
            volTop={volTop}
            volH={volH}
            volMax={volMax}
            showVolume={showVolume}
          />
        ))}

        {showVolume && volMaSeries && (
          <path
            d={seriesPath(volMaSeries.slice(start, start + count), volY)}
            fill="none"
            stroke="var(--ma5)"
            strokeWidth={1}
            opacity={0.85}
          />
        )}

        {overlays.ma &&
          maSeries.map((series, i) => (
            <path
              key={`ma-${i}`}
              d={priceLine(series)}
              fill="none"
              stroke={MA_COLORS[i % MA_COLORS.length]}
              strokeWidth={1.1}
            />
          ))}

        {overlays.ema &&
          emaSeries.map((series, i) => (
            <path
              key={`ema-${i}`}
              d={priceLine(series)}
              fill="none"
              stroke={EMA_COLORS[i % EMA_COLORS.length]}
              strokeWidth={1.1}
              strokeDasharray="5 3"
            />
          ))}

        {overlays.boll && bollSeries && (
          <g>
            <path
              d={priceLine(bollSeries.upper)}
              fill="none"
              stroke={BOLL_COLOR}
              strokeWidth={1}
              strokeDasharray="4 3"
            />
            <path
              d={priceLine(bollSeries.mid)}
              fill="none"
              stroke={BOLL_COLOR}
              strokeWidth={1.1}
            />
            <path
              d={priceLine(bollSeries.lower)}
              fill="none"
              stroke={BOLL_COLOR}
              strokeWidth={1}
              strokeDasharray="4 3"
            />
          </g>
        )}

        {overlays.channel && channelSeries && (
          <g>
            <path
              d={priceLine(channelSeries.upper)}
              fill="none"
              stroke={CHANNEL_COLOR}
              strokeWidth={1}
              strokeDasharray="6 4"
            />
            <path
              d={priceLine(channelSeries.lower)}
              fill="none"
              stroke={CHANNEL_COLOR}
              strokeWidth={1}
              strokeDasharray="6 4"
            />
          </g>
        )}

        {overlays.sr &&
          srLevels.map((lv, i) => {
            const ly = y(lv.price);
            if (ly < padTop || ly > padTop + priceH) return null;
            const color = lv.kind === "support" ? "var(--up-color)" : "var(--down-color)";
            return (
              <g key={`${lv.kind}-${lv.price}-${i}`}>
                <line
                  x1={padLeft}
                  x2={padLeft + plotW}
                  y1={ly}
                  y2={ly}
                  stroke={color}
                  strokeDasharray="6 4"
                  opacity={0.45}
                />
                <text className="chart-axis" x={padLeft + 4} y={ly - 3} opacity={0.85}>
                  {`${lv.kind === "support" ? "S" : "R"} ${lv.price.toFixed(digits)}`}
                </text>
              </g>
            );
          })}

        {indNode}

        {subSeries && (
          <text className="chart-axis" x={padLeft + 2} y={indTop + 11}>
            <tspan>{subTitle}</tspan>
            {subLegend.map((item) => (
              <tspan key={item.label} fill={item.color} dx={8}>
                {`${item.label} ${item.value}`}
              </tspan>
            ))}
          </text>
        )}

        <line
          x1={padLeft}
          x2={padLeft + plotW}
          y1={lastY}
          y2={lastY}
          stroke={lastColor}
          strokeDasharray="4 4"
          opacity={0.65}
        />
        <rect
          x={padLeft + plotW + 3}
          y={lastY - 8}
          width={58}
          height={16}
          rx={3}
          fill={lastColor}
        />
        <text className="chart-tag" x={padLeft + plotW + 32} y={lastY + 4} textAnchor="middle">
          {lastBar.close.toFixed(digits)}
        </text>

        {labelIdx.map((i, k) => (
          <text
            key={i}
            className="chart-axis"
            x={cx(i)}
            y={H - 5}
            textAnchor={k === 0 ? "start" : k === labelIdx.length - 1 ? "end" : "middle"}
          >
            {shortDt(view[i].dt)}
          </text>
        ))}

        {hover !== null && (
          <g pointerEvents="none">
            <line
              x1={cx(hover)}
              x2={cx(hover)}
              y1={padTop}
              y2={indH > 0 ? indTop + indH : showVolume ? volTop + volH : padTop + priceH}
              stroke="var(--crosshair)"
              strokeDasharray="3 3"
              opacity={0.7}
            />
            {cursorY !== null && (
              <>
                <line
                  x1={padLeft}
                  x2={padLeft + plotW}
                  y1={cursorY}
                  y2={cursorY}
                  stroke="var(--crosshair)"
                  strokeDasharray="3 3"
                  opacity={0.5}
                />
                <rect
                  x={padLeft + plotW + 3}
                  y={cursorY - 8}
                  width={58}
                  height={16}
                  rx={3}
                  fill="var(--panel-3)"
                  stroke="var(--line-strong)"
                />
                <text className="chart-axis" x={padLeft + plotW + 32} y={cursorY + 4} textAnchor="middle">
                  {(max - ((cursorY - padTop) / priceH) * span).toFixed(digits)}
                </text>
              </>
            )}
          </g>
        )}
      </svg>

      <div className={`kline-legend ${up ? "up" : "down"}`}>
        <span className="mono kline-legend-dt">{legendBar.dt}</span>
        <span>开 <b>{legendBar.open.toFixed(digits)}</b></span>
        <span>高 <b>{legendBar.high.toFixed(digits)}</b></span>
        <span>低 <b>{legendBar.low.toFixed(digits)}</b></span>
        <span>收 <b>{legendBar.close.toFixed(digits)}</b></span>
        <span className="muted">量 <b>{legendBar.volume.toLocaleString("zh-CN")}</b></span>
        <span className="muted">持仓 <b>{legendBar.open_interest.toLocaleString("zh-CN")}</b></span>
        {overlayLegend.map((item) => (
          <span key={item.key} style={{ color: item.color }}>
            {item.label} {item.value}
          </span>
        ))}
      </div>

      {showSettings && (
        <IndicatorSettings
          params={params}
          indicator={indicator}
          onChange={setParams}
          onClose={() => setShowSettings(false)}
          onReset={() => setParams(cloneIndicatorParams(DEFAULT_INDICATOR_PARAMS))}
        />
      )}
    </div>
  );
}

/** 分时图分钟成交量柱：props 全为原始值/稳定引用，实时价变化时历史柱 memo 命中。 */
const VolumeBar = memo(function VolumeBar({
  bar,
  x,
  width,
  color,
  volTop,
  volH,
  volMax,
}: {
  bar: MarketBar;
  x: number;
  width: number;
  color: string;
  volTop: number;
  volH: number;
  volMax: number;
}) {
  const volY = (v: number) => volTop + volH - (v / volMax) * volH;
  return (
    <rect
      x={x}
      y={volY(bar.volume)}
      width={width}
      height={Math.max(volY(0) - volY(bar.volume), 1)}
      fill={color}
      opacity={0.55}
    />
  );
});

/**
 * 分时图：按 1 分钟收盘价绘制价格线与均价线，下方为分钟成交量。
 * `base` 通常是昨收，用于零轴与涨跌配色；`last` 让实时价并入最后一根分钟线。
 */
export function IntradayChart({
  bars,
  base,
  last,
  tickSize,
}: {
  bars: MarketBar[];
  base?: number | null;
  last?: number | null;
  tickSize?: number;
}) {
  const wrapRef = useRef<HTMLDivElement>(null);
  const [size, setSize] = useState({ w: 900, h: 420 });
  const [hover, setHover] = useState<number | null>(null);

  useEffect(() => {
    const el = wrapRef.current;
    if (!el) return;
    const measure = () => {
      const rect = el.getBoundingClientRect();
      setSize({ w: Math.max(320, Math.round(rect.width)), h: Math.max(240, Math.round(rect.height)) });
    };
    measure();
    const ro = new ResizeObserver(measure);
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  const len = bars.length;
  if (len === 0) return <Empty text="暂无分时数据" />;

  const digits = priceDigits(tickSize);
  const live = last ?? null;
  const prices = bars.map((b, i) => (i === len - 1 && live !== null ? live : b.close));
  const ref = base ?? prices[0];

  // 均价线：按成交量加权的累计成交价，无量时退回算术均值。
  const avg: number[] = [];
  let amount = 0;
  let volumeSum = 0;
  for (let i = 0; i < len; i += 1) {
    amount += prices[i] * bars[i].volume;
    volumeSum += bars[i].volume;
    avg.push(volumeSum > 0 ? amount / volumeSum : prices.slice(0, i + 1).reduce((a, b) => a + b, 0) / (i + 1));
  }

  const W = size.w;
  const H = size.h;
  const padLeft = 10;
  const padRight = 62;
  const padTop = 14;
  const padBottom = 20;
  const gap = 10;
  const volH = Math.max(40, Math.round(H * 0.18));
  const plotW = Math.max(W - padLeft - padRight, 1);
  const priceH = Math.max(H - padTop - padBottom - volH - gap, 40);

  // 单次遍历取极值，避免实时刷新时反复分配中间数组；实时价并入尾根极值。
  let rawMin = ref;
  let rawMax = ref;
  let volMax = 1;
  for (const b of bars) {
    if (b.low < rawMin) rawMin = b.low;
    if (b.high > rawMax) rawMax = b.high;
    if (b.volume > volMax) volMax = b.volume;
  }
  if (live !== null) {
    if (live < rawMin) rawMin = live;
    if (live > rawMax) rawMax = live;
  }
  const rawSpan = rawMax - rawMin || Math.max(rawMax * 0.01, 1);
  const min = rawMin - rawSpan * 0.06;
  const max = rawMax + rawSpan * 0.06;
  const span = max - min;

  const step = plotW / Math.max(len, 1);
  const x = (i: number) => padLeft + (i + 0.5) * step;
  const y = (p: number) => padTop + ((max - p) / span) * priceH;
  const volTop = padTop + priceH + gap;

  const tone = prices[len - 1] >= ref ? "var(--up-color)" : "var(--down-color)";
  const linePath = prices.map((p, i) => `${i === 0 ? "M" : "L"}${x(i).toFixed(2)},${y(p).toFixed(2)}`).join(" ");
  const areaPath = `${linePath} L${x(len - 1).toFixed(2)},${y(min).toFixed(2)} L${x(0).toFixed(2)},${y(min).toFixed(2)} Z`;
  const avgPath = avg.map((p, i) => `${i === 0 ? "M" : "L"}${x(i).toFixed(2)},${y(p).toFixed(2)}`).join(" ");

  const grid = Array.from({ length: 5 }, (_, i) => max - (span * i) / 4);
  const labelCount = 5;
  const labelIdx = [
    ...new Set(Array.from({ length: labelCount }, (_, i) => Math.round(((len - 1) * i) / (labelCount - 1)))),
  ];

  const hoverIndex = hover === null ? null : Math.min(Math.max(hover, 0), len - 1);
  const shown = hoverIndex ?? len - 1;
  const shownPrice = prices[shown];
  const shownAvg = avg[shown];

  return (
    <div className="kline intraday" ref={wrapRef}>
      <svg
        width={W}
        height={H}
        onPointerMove={(ev) => {
          const rect = ev.currentTarget.getBoundingClientRect();
          const i = Math.floor((ev.clientX - rect.left - padLeft) / step);
          setHover(i >= 0 && i < len ? i : null);
        }}
        onPointerLeave={() => setHover(null)}
        role="img"
        aria-label="分时图"
      >
        <defs>
          <linearGradient id="intraday-fill" x1="0" y1="0" x2="0" y2="1">
            <stop offset="0%" stopColor={tone} stopOpacity={0.28} />
            <stop offset="100%" stopColor={tone} stopOpacity={0.02} />
          </linearGradient>
        </defs>

        {grid.map((p) => (
          <g key={p}>
            <line
              x1={padLeft}
              x2={padLeft + plotW}
              y1={y(p)}
              y2={y(p)}
              stroke="var(--line)"
              strokeDasharray="2 4"
            />
            <text className="chart-axis" x={padLeft + plotW + 8} y={y(p) + 3}>
              {p.toFixed(digits)}
            </text>
          </g>
        ))}

        <line
          x1={padLeft}
          x2={padLeft + plotW}
          y1={y(ref)}
          y2={y(ref)}
          stroke="var(--muted)"
          strokeDasharray="4 4"
          opacity={0.6}
        />
        <text className="chart-axis" x={padLeft + plotW + 8} y={y(ref) + 3} opacity={0.7}>
          {ref.toFixed(digits)}
        </text>

        <path d={areaPath} fill="url(#intraday-fill)" />
        <path d={linePath} fill="none" stroke={tone} strokeWidth={1.4} />
        <path d={avgPath} fill="none" stroke="var(--ma5)" strokeWidth={1.1} opacity={0.9} />

        <line x1={padLeft} x2={padLeft + plotW} y1={volTop} y2={volTop} stroke="var(--line)" />
        <text className="chart-tip-label" x={padLeft + 2} y={volTop + 11}>
          VOL
        </text>
        {bars.map((b, i) => (
          <VolumeBar
            key={b.dt}
            bar={b}
            x={x(i) - Math.max(step * 0.32, 0.5)}
            width={Math.max(step * 0.64, 1)}
            color={prices[i] >= ref ? "var(--up-color)" : "var(--down-color)"}
            volTop={volTop}
            volH={volH}
            volMax={volMax}
          />
        ))}

        {labelIdx.map((i, k) => (
          <text
            key={i}
            className="chart-axis"
            x={x(i)}
            y={H - 4}
            textAnchor={k === 0 ? "start" : k === labelIdx.length - 1 ? "end" : "middle"}
          >
            {bars[i].dt.slice(11, 16)}
          </text>
        ))}

        {hoverIndex !== null && (
          <g pointerEvents="none">
            <line
              x1={x(hoverIndex)}
              x2={x(hoverIndex)}
              y1={padTop}
              y2={volTop + volH}
              stroke="var(--crosshair)"
              strokeDasharray="3 3"
              opacity={0.65}
            />
            <circle cx={x(hoverIndex)} cy={y(prices[hoverIndex])} r={3} fill={tone} />
          </g>
        )}
      </svg>

      <div className={`kline-legend ${shownPrice >= ref ? "up" : "down"}`}>
        <span className="mono kline-legend-dt">{bars[shown].dt}</span>
        <span>价 <b>{shownPrice.toFixed(digits)}</b></span>
        <span style={{ color: "var(--ma5)" }}>均 {shownAvg.toFixed(digits)}</span>
        <span>
          涨跌 <b>{`${shownPrice - ref > 0 ? "+" : ""}${(shownPrice - ref).toFixed(digits)}`}</b>
          <b>{`  ${ref === 0 ? "-" : `${((shownPrice - ref) / ref) * 100 > 0 ? "+" : ""}${(((shownPrice - ref) / ref) * 100).toFixed(2)}%`}`}</b>
        </span>
        <span className="muted">量 <b>{bars[shown].volume.toLocaleString("zh-CN")}</b></span>
        <span className="muted">持仓 <b>{bars[shown].open_interest.toLocaleString("zh-CN")}</b></span>
      </div>
    </div>
  );
}
