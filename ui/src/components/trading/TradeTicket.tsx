import { useEffect, useRef, useState } from "react";
import { api } from "../../api";
import { num, yuan } from "../../format";
import { Kbd, Tabs } from "../../ui";
import { priceDigits } from "../../watchlist";
import type { InstrumentSpec, ManualOrder, OptionGreeks, Position } from "../../types";
import { offsetText } from "./shared";

type Offset = ManualOrder["offset"];
/** 订单类型：市价/限价之外补条件单与即时单。 */
type Kind = "market" | "limit" | "stop" | "stop_limit" | "fak" | "fok";

const KIND_TEXT: Record<Kind, string> = {
  market: "市价",
  limit: "限价",
  stop: "条件市价",
  stop_limit: "条件限价",
  fak: "FAK 立即成交剩余撤销",
  fok: "FOK 全部成交否则撤销",
};

/** 下单面板：市价/限价、开平、手数步进、预估保证金与手续费、一键买卖。 */
export function TradeTicket({
  instrument,
  spec,
  lastPrice,
  bid,
  ask,
  canTrade,
  running,
  positions,
  onSubmit,
  hotkeys = false,
  pickPrice = null,
  underlyingPrice = null,
  available = null,
}: {
  instrument: string;
  spec?: InstrumentSpec;
  lastPrice: number | null;
  bid?: number | null;
  ask?: number | null;
  /** 期权标的期货最新价，用于估算卖方保证金与希腊值。 */
  underlyingPrice?: number | null;
  canTrade: boolean;
  running: boolean;
  positions: Position[];
  onSubmit: (order: ManualOrder) => Promise<void> | void;
  hotkeys?: boolean;
  /** 外部（盘口点击）传入的委托价。 */
  pickPrice?: { value: number; nonce: number } | null;
  /** 可用资金（分），用于开仓保证金不足预警；null 表示未知。 */
  available?: number | null;
}) {
  const [direction, setDirection] = useState<"buy" | "sell">("buy");
  const [offset, setOffset] = useState<Offset>("open");
  // 记住最近一次手数：跨合约沿用，隐私模式读不到时回退 1。
  const [qty, setQty] = useState(() => {
    try {
      const v = Number(window.localStorage.getItem("rt.ticket.qty"));
      return Number.isInteger(v) && v >= 1 ? v : 1;
    } catch {
      return 1;
    }
  });
  const [price, setPrice] = useState("");
  const [kind, setKind] = useState<Kind>("market");
  const [stopPrice, setStopPrice] = useState("");
  const [busy, setBusy] = useState(false);
  const [greeks, setGreeks] = useState<OptionGreeks | null>(null);

  const market = kind === "market";
  /** 需要委托价：限价/条件限价/FAK/FOK。 */
  const needsLimit = kind !== "market" && kind !== "stop";
  /** 需要触发价：条件市价/条件限价。 */
  const needsStop = kind === "stop" || kind === "stop_limit";

  const option = spec?.option ?? null;
  useEffect(() => {
    setGreeks(null);
    if (!option || lastPrice === null || lastPrice <= 0) return;
    if (underlyingPrice === null || underlyingPrice <= 0) return;
    let alive = true;
    api
      .optionGreeks({ instrument, forward: underlyingPrice, marketPrice: lastPrice })
      .then((g) => {
        if (alive) setGreeks(g);
      })
      .catch(() => undefined);
    return () => {
      alive = false;
    };
  }, [instrument, option?.strike_price, option?.option_type, lastPrice, underlyingPrice]);

  const tick = spec?.tick_size ?? 1;
  const digits = priceDigits(tick);

  /** 手数统一入口：写 localStorage 记住，跨合约沿用。 */
  const changeQty = (q: number) => {
    const next = Math.max(1, q);
    setQty(next);
    try {
      window.localStorage.setItem("rt.ticket.qty", String(next));
    } catch {
      // 写失败仅失去记忆。
    }
  };

  /** 失焦吸附：手输价格对齐到最小变动价位网格；空/非法输入原样保留。 */
  const snapPrice = (raw: string): string => {
    const v = Number(raw);
    if (!raw.trim() || !Number.isFinite(v) || v <= 0) return raw;
    return (Math.round(v / tick) * tick).toFixed(digits);
  };

  useEffect(() => {
    setPrice("");
  }, [instrument]);

  useEffect(() => {
    if (!pickPrice) return;
    setKind("limit");
    setPrice(String(pickPrice.value));
  }, [pickPrice]);

  const preset = (dir: "buy" | "sell", off: Offset, closeQty = 0) => {
    setDirection(dir);
    setOffset(off);
    if (off !== "open") {
      setKind("limit");
      if (closeQty > 0) setQty(closeQty);
      if (price.trim() === "" && lastPrice !== null) setPrice(String(lastPrice));
    }
  };

  const longQty = positions
    .filter((p) => p.side === "long")
    .reduce((acc, p) => acc + p.today_qty + p.yesterday_qty, 0);
  const shortQty = positions
    .filter((p) => p.side === "short")
    .reduce((acc, p) => acc + p.today_qty + p.yesterday_qty, 0);
  const closeable = direction === "sell" ? longQty : shortQty;

  const effectivePrice = market
    ? lastPrice
    : needsLimit
      ? price.trim() === ""
        ? null
        : Number(price)
      : stopPrice.trim() === ""
        ? null
        : Number(stopPrice);
  const preview =
    spec && effectivePrice !== null && effectivePrice > 0 && qty > 0
      ? (() => {
          const value = effectivePrice * spec.multiplier * qty;
          const rate =
            offset === "open"
              ? spec.commission_open
              : offset === "close_today"
                ? (spec.commission_close_today ?? spec.commission_close)
                : spec.commission_close;
          // 期权买方占用权利金，卖方占用保证金；平仓不增加占用。
          const margin = spec.option
            ? offset !== "open"
              ? 0
              : direction === "buy"
                ? value
                : (underlyingPrice ?? spec.option.strike_price) *
                  spec.multiplier *
                  qty *
                  (spec.option.sell_margin_rate ?? spec.margin_rate)
            : value * spec.margin_rate;
          return {
            // 金额统一按「分」返回，与展示层 format.yuan 对齐。
            value: Math.round(value * 100),
            margin: Math.round(margin * 100),
            commission: typeof rate === "number" ? value * rate : rate.per_lot * qty,
          };
        })()
      : null;

  const canSubmit =
    canTrade &&
    qty > 0 &&
    (market || (needsLimit && price.trim() !== "" && Number(price) > 0)) &&
    (!needsStop || (stopPrice.trim() !== "" && Number(stopPrice) > 0));

  const submit = async (dir: "buy" | "sell" = direction, off: Offset = offset) => {
    if (!canSubmit || busy) return;
    // 国内交易所（INE/DCE/CZCE 等）不接受 CTP 的 AnyPrice 市价单，会直接
    // 拒单「不被支持的报单类型」。市价单统一带上盘口价/最新价，后端据此
    // 转成限价单发出；中金所仍保留真正的市价单。
    const marketPrice = dir === "buy" ? (ask ?? lastPrice) : (bid ?? lastPrice);
    setBusy(true);
    try {
      await onSubmit({
        instrument,
        direction: dir,
        offset: off,
        qty,
        price: market ? marketPrice : needsLimit ? Number(price) : null,
        market,
        order_type: kind,
        stop_price: needsStop ? Number(stopPrice) : null,
        // 单腿补单是账户级操作，不归属任何组合。
        combo: null,
      });
    } finally {
      setBusy(false);
    }
  };

  // 键盘快捷下单：B 买开 / S 卖开 / M 市价 / L 限价 / Enter 提交。
  const submitRef = useRef(submit);
  submitRef.current = submit;

  useEffect(() => {
    if (!hotkeys) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.ctrlKey || e.metaKey || e.altKey) return;
      const el = e.target as HTMLElement | null;
      const tag = el?.tagName;
      if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT" || el?.isContentEditable) return;
      if (tag === "BUTTON") return;
      const key = e.key.toLowerCase();
      if (key === "b") {
        e.preventDefault();
        setDirection("buy");
        setOffset("open");
      } else if (key === "s") {
        e.preventDefault();
        setDirection("sell");
        setOffset("open");
      } else if (key === "m") {
        setKind("market");
      } else if (key === "l") {
        setKind("limit");
      } else if (e.key === "Enter") {
        e.preventDefault();
        void submitRef.current();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [hotkeys]);

  const chooseLimit = (value: number | null) => {
    setKind("limit");
    if (value !== null) setPrice(String(value));
  };

  return (
    <div className="ticket">
      <div className="ticket-head">
        <div>
          <span className="mono ticket-symbol">{instrument}</span>
          <span className="tag">{spec?.name ?? "合约"}</span>
        </div>
        <span className="muted small">乘数 {spec?.multiplier ?? "-"} · tick {spec?.tick_size ?? "-"}</span>
      </div>

      {option && (
        <div className="muted small" style={{ padding: "0 0 0.64rem", lineHeight: 1.6 }}>
          {option.option_type === "call" ? "看涨" : "看跌"} · 行权价 {option.strike_price} · 标的{" "}
          {option.underlying}
          {option.expiry_date ? ` · 到期 ${option.expiry_date}` : ""}
          {greeks
            ? ` · IV ${(greeks.volatility * 100).toFixed(1)}% · Δ ${greeks.delta.toFixed(3)} · Γ ${greeks.gamma.toFixed(4)} · Vega ${greeks.vega.toFixed(2)} · Θ/日 ${(greeks.theta / 365).toFixed(3)}`
            : underlyingPrice
              ? " · 希腊值计算中…"
              : " · 订阅标的后显示希腊值"}
        </div>
      )}

      <div className="ticket-quicks">
        <button className="quick-buy" onClick={() => preset("buy", "open")}>买开</button>
        <button className="quick-sell" onClick={() => preset("sell", "open")}>卖开</button>
        <button onClick={() => preset("sell", "close", longQty)} disabled={longQty === 0}>
          平多
        </button>
        <button onClick={() => preset("buy", "close", shortQty)} disabled={shortQty === 0}>
          平空
        </button>
      </div>

      <div className="ticket-form">
        <div className="ticket-line">
          <span className="ticket-label">方向</span>
          <Tabs
            items={[
              { key: "buy", label: "买入" },
              { key: "sell", label: "卖出" },
            ]}
            value={direction}
            onChange={setDirection}
            className="ticket-seg"
          />
        </div>

        <div className="ticket-line">
          <span className="ticket-label">开平</span>
          <select value={offset} onChange={(e) => setOffset(e.target.value as Offset)}>
            <option value="open">开仓</option>
            <option value="close">平仓</option>
            <option value="close_today">平今</option>
            <option value="close_yesterday">平昨</option>
          </select>
        </div>

        <div className="ticket-line">
          <span className="ticket-label">类型</span>
          <select
            value={kind}
            onChange={(e) => {
              const next = e.target.value as Kind;
              setKind(next);
              const needsPx = next !== "market" && next !== "stop";
              if (needsPx && price.trim() === "" && lastPrice !== null) setPrice(String(lastPrice));
              if ((next === "stop" || next === "stop_limit") && stopPrice.trim() === "" && lastPrice !== null) {
                setStopPrice(String(lastPrice));
              }
            }}
            title="条件单由本地引擎触发（柜台不支持通用条件单）"
          >
            {(Object.keys(KIND_TEXT) as Kind[]).map((k) => (
              <option key={k} value={k}>
                {KIND_TEXT[k]}
              </option>
            ))}
          </select>
        </div>

        {needsStop && (
          <div className="ticket-price-row" title={direction === "buy" ? "最新价 ≥ 触发价时买入" : "最新价 ≤ 触发价时卖出"}>
            <button onClick={() => setStopPrice(String(Math.max(tick, Number(stopPrice || 0) - tick)))}>
              −
            </button>
            <input
              inputMode="decimal"
              value={stopPrice}
              onChange={(e) => setStopPrice(e.target.value)}
              onBlur={() => setStopPrice((p) => snapPrice(p))}
              placeholder="触发价"
              aria-label="条件单触发价"
            />
            <button onClick={() => setStopPrice(String(Number(stopPrice || 0) + tick))}>＋</button>
          </div>
        )}

        {needsLimit && (
          <>
            <div className="ticket-price-row">
              <button title="减一个 tick" onClick={() => setPrice(String(Math.max(tick, Number(price || 0) - tick)))}>
                −
              </button>
              <input
                inputMode="decimal"
                value={price}
                onChange={(e) => setPrice(e.target.value)}
                onBlur={() => setPrice((p) => snapPrice(p))}
                placeholder={lastPrice === null ? "价格" : String(lastPrice)}
              />
              <button title="加一个 tick" onClick={() => setPrice(String(Number(price || 0) + tick))}>
                ＋
              </button>
            </div>
            <div className="ticket-price-chips">
              <button onClick={() => chooseLimit(bid ?? null)} disabled={bid == null}>
                买一 {num(bid ?? null, digits)}
              </button>
              <button onClick={() => chooseLimit(lastPrice)} disabled={lastPrice === null}>
                最新 {num(lastPrice, digits)}
              </button>
              <button onClick={() => chooseLimit(ask ?? null)} disabled={ask == null}>
                卖一 {num(ask ?? null, digits)}
              </button>
            </div>
          </>
        )}

        <div className="ticket-line">
          <span className="ticket-label">手数</span>
          <div className="qty-row">
            <button onClick={() => changeQty(qty - 1)}>−</button>
            <input
              type="number"
              min={1}
              value={qty}
              onChange={(e) => changeQty(Number(e.target.value) || 1)}
            />
            <button onClick={() => changeQty(qty + 1)}>＋</button>
            {[1, 2, 5, 10, 20].map((n) => (
              <button key={n} className={qty === n ? "active" : ""} onClick={() => changeQty(n)}>
                {n}
              </button>
            ))}
          </div>
        </div>
        {offset !== "open" && closeable > 0 && (
          <p className="muted small ticket-note">当前可平 {closeable} 手</p>
        )}
      </div>

      <div className="ticket-preview">
        <div>
          <span className="muted">
            {spec?.option && direction === "buy" && offset === "open" ? "预估权利金" : "预估保证金"}
          </span>
          <b className="mono">{preview ? yuan(preview.margin) : "-"}</b>
        </div>
        <div>
          <span className="muted">预估手续费</span>
          <b className="mono">{preview ? num(preview.commission, 2) : "-"}</b>
        </div>
        <div>
          <span className="muted">合约价值</span>
          <b className="mono">{preview ? yuan(preview.value) : "-"}</b>
        </div>
      </div>
      {offset === "open" && preview && available !== null && preview.margin > available && (
        <p className="ticket-warn">
          预估保证金 {yuan(preview.margin)} 元 &gt; 可用资金 {yuan(available)} 元，可能被风控拒单
        </p>
      )}

      <div className="ticket-actions">
        <button
          className="order-btn buy"
          onClick={() => void submit("buy", offset)}
          disabled={!canSubmit || busy}
        >
          买入{offset === "open" ? "开仓" : offsetText[offset]}
        </button>
        <button
          className="order-btn sell"
          onClick={() => void submit("sell", offset)}
          disabled={!canSubmit || busy}
        >
          卖出{offset === "open" ? "开仓" : offsetText[offset]}
        </button>
      </div>
      <div className="ticket-foot">
        {running ? (
          hotkeys ? (
            <span>
              <Kbd>B</Kbd> 买 <Kbd>S</Kbd> 卖 <Kbd>Enter</Kbd> 提交
            </span>
          ) : (
            <span>点击按钮一键下单</span>
          )
        ) : (
          <span className="down">交易会话未运行，请先启动模拟盘或实盘</span>
        )}
      </div>
    </div>
  );
}
