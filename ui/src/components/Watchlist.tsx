import { memo } from "react";
import type { MarketQuote } from "../types";
import { useFlash } from "../ui";
import { periodLabel, priceDigits } from "../watchlist";

export interface WatchRow {
  instrument: string;
  /** 行情数据模块返回的合约名称。 */
  name: string;
  quote: MarketQuote | null;
}

/** memo 行组件：useMarketFeed 保证未变化的行引用不变，tick 推送只重渲染命中的行。 */
const WatchRowView = memo(function WatchRowView({
  row,
  active,
  digits,
  streaming,
  onPick,
  onRemove,
}: {
  row: WatchRow;
  active: boolean;
  digits: number;
  streaming: boolean;
  onPick: (instrument: string) => void;
  onRemove: (instrument: string) => void;
}) {
  const q = row.quote;
  const flash = useFlash(q?.last);
  const tone = !q || q.change_pct === 0 ? "" : q.change_pct > 0 ? "up" : "down";

  return (
    <div
      role="button"
      tabIndex={0}
      className={`watch-row ${active ? "active" : ""}`}
      onClick={() => onPick(row.instrument)}
      onKeyDown={(e) => {
        if (e.key === "Enter" || e.key === " ") {
          e.preventDefault();
          onPick(row.instrument);
        }
      }}
    >
      <span className="watch-code">
        <span className="mono">{row.instrument}</span>
        <span className="watch-sub">
          {row.name ? `${row.name} · ` : ""}
          {q ? periodLabel(q.period) : "无行情"}
          {streaming ? " · 实时" : ""}
        </span>
      </span>
      <span className={`watch-last mono ${tone} ${flash ? `flash-${flash}` : ""}`}>
        {q ? q.last.toFixed(digits) : "—"}
      </span>
      <span className={`watch-chg mono ${tone}`}>
        {q ? `${q.change_pct > 0 ? "+" : ""}${q.change_pct.toFixed(2)}%` : "—"}
      </span>
      <button
        className="watch-remove"
        title="删除自选并取消订阅"
        onClick={(e) => {
          e.stopPropagation();
          onRemove(row.instrument);
        }}
      >
        ×
      </button>
    </div>
  );
});

/** 自选合约报价表：交易台与行情页共用。 */
export function WatchTable({
  rows,
  selected,
  tickSizeOf,
  streaming,
  onPick,
  onRemove,
}: {
  rows: WatchRow[];
  selected: string | null;
  tickSizeOf: (instrument: string) => number | undefined;
  streaming: boolean;
  onPick: (instrument: string) => void;
  onRemove: (instrument: string) => void;
}) {
  return (
    <div className="watch-table">
      <div className="watch-head">
        <span>合约</span>
        <span>最新</span>
        <span>涨跌</span>
        <span />
      </div>
      <div className="watch-body">
        {rows.length === 0 && <p className="muted small watch-empty">自选为空，输入合约代码添加</p>}
        {rows.map((row) => (
          <WatchRowView
            key={row.instrument}
            row={row}
            active={selected === row.instrument}
            digits={priceDigits(tickSizeOf(row.instrument))}
            streaming={streaming}
            onPick={onPick}
            onRemove={onRemove}
          />
        ))}
      </div>
    </div>
  );
}
