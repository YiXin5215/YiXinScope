import { num } from "../../format";
import type { MdTick } from "../../types";
import { priceDigits } from "../../watchlist";
import { type TapeTick } from "./shared";

const DEPTH_LABELS = ["一", "二", "三", "四", "五"];
const DEPTH_ROWS = 5;

/** 把柜台深度补齐成固定五档，缺失档位留空以便占位展示。 */
function depthRows(
  levels: { price: number; volume: number }[] | undefined,
  fallback: number | null,
): ({ price: number; volume: number } | null)[] {
  const out: ({ price: number; volume: number } | null)[] = Array.from({ length: DEPTH_ROWS }, () => null);
  if (levels && levels.length > 0) {
    for (let i = 0; i < Math.min(DEPTH_ROWS, levels.length); i += 1) out[i] = levels[i];
  } else if (fallback !== null) {
    out[0] = { price: fallback, volume: 0 };
  }
  return out;
}

/** 盘口：CTP 五档买卖价与挂单量，未连接时保留空档占位并结合涨跌停位置。 */
export function DepthPanel({
  tick,
  last,
  tickSize,
  onPick,
}: {
  tick: MdTick | null;
  last: number | null;
  tickSize: number;
  onPick?: (price: number) => void;
}) {
  const digits = priceDigits(tickSize);
  const ask = tick?.ask1 ?? null;
  const bid = tick?.bid1 ?? null;
  const spread = ask !== null && bid !== null ? ask - bid : null;
  const up = tick?.limit_up ?? null;
  const down = tick?.limit_down ?? null;
  const lastPx = last ?? tick?.last ?? null;
  const ratio = up !== null && down !== null && up > down && lastPx !== null
    ? Math.max(0, Math.min(100, ((lastPx - down) / (up - down)) * 100))
    : null;

  const pick = (price: number | null) => {
    if (price !== null && onPick) onPick(price);
  };

  const asks = depthRows(tick?.asks, ask);
  const bids = depthRows(tick?.bids, bid);

  return (
    <div className="depth-panel">
      <div className="depth-book">
        <div className="depth-side-label">卖盘</div>
        {[...asks].reverse().map((lv, i) => {
          const level = DEPTH_ROWS - i;
          return (
            <button
              key={`ask-${level}`}
              className="depth-level ask-block"
              onClick={() => pick(lv?.price ?? null)}
              disabled={!lv}
              title={lv ? `卖${DEPTH_LABELS[level - 1]} 点击填入委托价` : undefined}
            >
              <span className="depth-tag">卖{DEPTH_LABELS[level - 1]}</span>
              <span className="depth-price mono down">{num(lv?.price ?? null, digits)}</span>
              <span className="depth-vol mono">{lv && lv.volume > 0 ? lv.volume.toLocaleString("zh-CN") : ""}</span>
            </button>
          );
        })}
        <div className="depth-mid">
          <span className="muted">价差</span>
          <span className="mono">{num(spread, digits)}</span>
          <span className="muted">最新</span>
          <span className="mono">{num(lastPx, digits)}</span>
        </div>
        {bids.map((lv, i) => (
          <button
            key={`bid-${i + 1}`}
            className="depth-level bid-block"
            onClick={() => pick(lv?.price ?? null)}
            disabled={!lv}
            title={lv ? `买${DEPTH_LABELS[i]} 点击填入委托价` : undefined}
          >
            <span className="depth-tag">买{DEPTH_LABELS[i]}</span>
            <span className="depth-price mono up">{num(lv?.price ?? null, digits)}</span>
            <span className="depth-vol mono">{lv && lv.volume > 0 ? lv.volume.toLocaleString("zh-CN") : ""}</span>
          </button>
        ))}
        <div className="depth-side-label">买盘</div>
      </div>

      {ratio !== null && (
        <div className="limit-meter" title={`跌停 ${num(down, digits)} / 涨停 ${num(up, digits)}`}>
          <span className="limit-meter-label down">跌停</span>
          <div className="limit-meter-track">
            <span className="limit-meter-dot" style={{ left: `${ratio}%` }} />
          </div>
          <span className="limit-meter-label up">涨停</span>
        </div>
      )}

      <div className="depth-stats">
        <div>
          <span className="muted">涨停</span>
          <b className="mono up">{num(up, digits)}</b>
        </div>
        <div>
          <span className="muted">跌停</span>
          <b className="mono down">{num(down, digits)}</b>
        </div>
        <div>
          <span className="muted">成交量</span>
          <b className="mono">{tick ? tick.volume.toLocaleString("zh-CN") : "-"}</b>
        </div>
        <div>
          <span className="muted">持仓量</span>
          <b className="mono">{tick ? tick.open_interest.toLocaleString("zh-CN") : "-"}</b>
        </div>
      </div>
      {!tick && <p className="muted small depth-note">连接实时行情后显示盘口与涨跌停。</p>}
    </div>
  );
}

/** 实时成交明细：逐笔价格与现量，带买卖方向箭头。 */
export function TickTape({ ticks, tickSize }: { ticks: TapeTick[]; tickSize: number }) {
  const digits = priceDigits(tickSize);
  return (
    <div className="tape">
      <div className="tape-head">
        <span>时间</span>
        <span>价格</span>
        <span>现量</span>
      </div>
      <div className="tape-body">
        {ticks.length === 0 && <p className="muted small tape-empty">等待行情推送…</p>}
        {ticks.map((t, i) => (
          <div className="tape-row" key={`${t.dt}-${i}`}>
            <span className="mono muted">{t.dt}</span>
            <span className={`mono ${t.dir > 0 ? "up" : t.dir < 0 ? "down" : ""}`}>
              {num(t.price, digits)}
            </span>
            <span className={`mono ${t.dir > 0 ? "up" : t.dir < 0 ? "down" : ""}`}>
              {t.volume.toLocaleString("zh-CN")}
            </span>
          </div>
        ))}
      </div>
    </div>
  );
}
