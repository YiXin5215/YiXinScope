import { Fragment, useState } from "react";
import { money, num, signed } from "../../format";
import { Empty, SortTh } from "../../ui";
import type { Account, InstrumentSpec, Order, Position, PositionStopView } from "../../types";
import { ACTIVE_STATUS, toneOf } from "./shared";

/** 单个持仓的止损止盈输入（tick 数，全 0 表示清除覆盖）。 */
export interface StopLevelsInput {
  stop_loss_ticks: number;
  take_profit_ticks: number;
  trailing_ticks: number;
}

type CloseOffset = "close_today" | "close_yesterday";
type PositionSortKey = "instrument" | "qty" | "pnl" | "margin";

/** 只有上期所/能源中心需要区分平今/平昨。 */
const needsTodaySplit = (instrument: string) =>
  instrument.startsWith("SHFE.") || instrument.startsWith("INE.");

/** 持仓表：汇总、排序、部分平仓、反手、持仓级止损。 */
export function PositionsTable({
  positions,
  lastPrices,
  specOf,
  canTrade,
  stops,
  orders,
  account,
  readOnly,
  onCloseQty,
  onReverseQty,
  onSetStop,
  onCloseSide,
  onPick,
}: {
  positions: Position[];
  lastPrices: Record<string, number>;
  specOf: (id: string) => InstrumentSpec | undefined;
  canTrade: boolean;
  stops?: PositionStopView[];
  orders?: Order[];
  account?: Account | null;
  readOnly?: boolean;
  onCloseQty?: (p: Position, qty: number, offset?: CloseOffset) => void;
  onReverseQty?: (p: Position, qty: number) => void;
  onSetStop?: (p: Position, levels: StopLevelsInput) => void;
  onCloseSide?: (side: "long" | "short") => void;
  onPick?: (instrument: string) => void;
}) {
  const [editing, setEditing] = useState<string | null>(null);
  const [editKind, setEditKind] = useState<"close" | "reverse" | "stop">("close");
  const [editQty, setEditQty] = useState(1);
  const [editOffset, setEditOffset] = useState<CloseOffset | "">("");
  const [stopForm, setStopForm] = useState<StopLevelsInput>({
    stop_loss_ticks: 0,
    take_profit_ticks: 0,
    trailing_ticks: 0,
  });
  const [sortKey, setSortKey] = useState<PositionSortKey | null>(null);
  const [sortAsc, setSortAsc] = useState(true);

  if (positions.length === 0) return <Empty text="无持仓" />;

  const totalOf = (p: Position) => p.today_qty + p.yesterday_qty;

  const pnlOf = (p: Position): number | null => {
    const spec = specOf(p.instrument);
    const ticks = lastPrices[p.instrument];
    if (spec && ticks !== undefined && ticks !== null) {
      const last = ticks * spec.tick_size;
      const diff = (last - p.avg_price) * spec.multiplier * totalOf(p);
      return p.side === "long" ? diff : -diff;
    }
    // 无最新价时回退柜台浮动盈亏（分）。
    if (p.float_pnl) return p.float_pnl / 100;
    return null;
  };

  const lastPriceOf = (p: Position) => {
    const spec = specOf(p.instrument);
    const ticks = lastPrices[p.instrument];
    if (!spec || ticks === undefined || ticks === null) return null;
    return ticks * spec.tick_size;
  };

  /** 在途平仓委托占用的手数。 */
  const pendingCloseOf = (p: Position) => {
    let qty = 0;
    for (const o of orders ?? []) {
      if (!ACTIVE_STATUS.has(o.status)) continue;
      const offset = o.request.offset;
      if (offset !== "close" && offset !== "close_today" && offset !== "close_yesterday") continue;
      const side = o.request.direction === "sell" ? "long" : "short";
      if (o.request.instrument !== p.instrument || side !== p.side) continue;
      qty += Math.max(0, o.request.qty - o.filled_qty);
    }
    return qty;
  };

  const stopOf = (p: Position) =>
    (stops ?? []).find((s) => s.instrument === p.instrument && s.side === p.side);

  const rows = (() => {
    if (!sortKey) return positions;
    const dir = sortAsc ? 1 : -1;
    return [...positions].sort((a, b) => {
      if (sortKey === "instrument") return a.instrument.localeCompare(b.instrument) * dir;
      if (sortKey === "qty") return (totalOf(a) - totalOf(b)) * dir;
      if (sortKey === "margin") return (a.margin - b.margin) * dir;
      return ((pnlOf(a) ?? 0) - (pnlOf(b) ?? 0)) * dir;
    });
  })();

  const totalQty = positions.reduce((sum, p) => sum + totalOf(p), 0);
  const totalPnl = positions.reduce((sum, p) => sum + (pnlOf(p) ?? 0), 0);
  const totalMargin = positions.reduce((sum, p) => sum + p.margin, 0);
  const totalRisk =
    account && account.equity > 0 ? (totalMargin / account.equity) * 100 : null;
  const showOps = !readOnly && Boolean(onCloseQty || onReverseQty || onSetStop);
  const colSpan = showOps ? 14 : 13;

  const toggleSort = (key: PositionSortKey) => {
    if (sortKey === key) {
      setSortAsc((v) => !v);
    } else {
      setSortKey(key);
      setSortAsc(true);
    }
  };

  const openPanel = (p: Position, kind: "close" | "reverse" | "stop") => {
    const key = `${p.instrument}-${p.side}`;
    setEditing(key);
    setEditKind(kind);
    const available = Math.max(0, totalOf(p) - pendingCloseOf(p));
    if (kind === "close") {
      setEditQty(Math.max(1, available));
      setEditOffset("");
    } else if (kind === "reverse") {
      setEditQty(Math.max(1, available));
    } else {
      const s = stopOf(p);
      setStopForm({
        stop_loss_ticks: s?.stop_loss_ticks ?? 0,
        take_profit_ticks: s?.take_profit_ticks ?? 0,
        trailing_ticks: s?.trailing_ticks ?? 0,
      });
    }
  };

  const submitPanel = (p: Position) => {
    if (editKind !== "stop" && !canTrade) return;
    if (editKind === "close") {
      onCloseQty?.(p, editQty, editOffset || undefined);
    } else if (editKind === "reverse") {
      onReverseQty?.(p, editQty);
    } else {
      onSetStop?.(p, stopForm);
    }
    setEditing(null);
  };

  return (
    <>
      <div className="row gap" style={{ padding: "0.64rem 0.96rem", flexWrap: "wrap", alignItems: "center" }}>
        <span>
          持仓 <b>{totalQty}</b> 手
        </span>
        <span className={toneOf(totalPnl)}>
          浮动盈亏 <b>{signed(totalPnl)}</b> 元
        </span>
        <span>
          保证金 <b>{money(totalMargin)}</b>
        </span>
        <span>
          风险度 <b>{totalRisk === null ? "-" : `${num(totalRisk, 1)}%`}</b>
        </span>
        {onCloseSide && (
          <>
            <button
              className="cell-btn"
              onClick={() => onCloseSide("long")}
              disabled={!canTrade}
            >
              平多
            </button>
            <button
              className="cell-btn"
              onClick={() => onCloseSide("short")}
              disabled={!canTrade}
            >
              平空
            </button>
          </>
        )}
      </div>
      <div className="table-wrap">
        <table>
          <thead>
            <tr>
              <SortTh
                label="合约"
                active={sortKey === "instrument"}
                ascending={sortAsc}
                onClick={() => toggleSort("instrument")}
              />
              <th scope="col">方向</th>
              <th scope="col">今仓</th>
              <th scope="col">昨仓</th>
              <SortTh
                label="总持仓"
                active={sortKey === "qty"}
                ascending={sortAsc}
                onClick={() => toggleSort("qty")}
              />
              <th scope="col">可平</th>
              <th scope="col">均价</th>
              <th scope="col">最新</th>
              <SortTh
                label="浮动盈亏"
                active={sortKey === "pnl"}
                ascending={sortAsc}
                onClick={() => toggleSort("pnl")}
              />
              <th scope="col">收益率</th>
              <SortTh
                label="保证金"
                active={sortKey === "margin"}
                ascending={sortAsc}
                onClick={() => toggleSort("margin")}
              />
              <th scope="col">风险度</th>
              <th scope="col">止损止盈</th>
              {showOps && <th scope="col">操作</th>}
            </tr>
          </thead>
          <tbody>
            {rows.map((p) => {
              const key = `${p.instrument}-${p.side}`;
              const pnl = pnlOf(p);
              const spec = specOf(p.instrument);
              const last = lastPriceOf(p);
              const total = totalOf(p);
              const available = Math.max(0, total - pendingCloseOf(p));
              const notional = spec ? p.avg_price * spec.multiplier * total : 0;
              const ret = pnl !== null && notional > 0 ? (pnl / notional) * 100 : null;
              const posRisk =
                account && account.equity > 0 ? (p.margin / account.equity) * 100 : null;
              const stop = stopOf(p);
              const stopParts: string[] = [];
              if (stop && stop.stop_loss_ticks > 0) stopParts.push(`损 ${stop.stop_loss_ticks}`);
              if (stop && stop.take_profit_ticks > 0) stopParts.push(`盈 ${stop.take_profit_ticks}`);
              if (stop && stop.trailing_ticks > 0) stopParts.push(`移 ${stop.trailing_ticks}`);
              const stopText = stopParts.length
                ? `${stopParts.join(" / ")}${stop?.overridden ? " *" : ""}`
                : "-";
              return (
                <Fragment key={key}>
                  <tr>
                    <td>
                      <button className="cell-link mono" onClick={() => onPick?.(p.instrument)}>
                        {p.instrument}
                      </button>
                      {spec && <span className="muted small"> · {spec.name}</span>}
                    </td>
                    <td className={p.side === "long" ? "up" : "down"}>
                      {p.side === "long" ? "多" : "空"}
                    </td>
                    <td>{p.today_qty}</td>
                    <td>{p.yesterday_qty}</td>
                    <td>{total}</td>
                    <td>{available}</td>
                    <td>{num(p.avg_price, 2)}</td>
                    <td>{last === null ? "-" : num(last, 2)}</td>
                    <td className={pnl === null ? "" : toneOf(pnl)}>
                      {pnl === null ? "-" : num(pnl, 2)}
                    </td>
                    <td className={ret === null ? "" : toneOf(ret)}>
                      {ret === null ? "-" : `${num(ret, 2)}%`}
                    </td>
                    <td>{money(p.margin)}</td>
                    <td>{posRisk === null ? "-" : `${num(posRisk, 1)}%`}</td>
                    <td title="单位：tick">{stopText}</td>
                    {showOps && (
                      <td>
                        <div className="row gap">
                          <button
                            className="cell-btn"
                            onClick={() => openPanel(p, "close")}
                            disabled={!canTrade}
                          >
                            平仓
                          </button>
                          {onReverseQty && (
                            <button
                              className="cell-btn"
                              onClick={() => openPanel(p, "reverse")}
                              disabled={!canTrade}
                            >
                              反手
                            </button>
                          )}
                          {onSetStop && (
                            <button
                              className="cell-btn"
                              onClick={() => openPanel(p, "stop")}
                              disabled={!canTrade}
                            >
                              止损
                            </button>
                          )}
                        </div>
                      </td>
                    )}
                  </tr>
                  {editing === key && (
                    <tr>
                      <td colSpan={colSpan}>
                        <div
                          className="row gap"
                          style={{ flexWrap: "wrap", alignItems: "center", padding: "0.32rem 0" }}
                        >
                          {editKind === "close" && (
                            <>
                              <span>数量</span>
                              <input
                                type="number"
                                min={1}
                                max={Math.max(1, available)}
                                value={editQty}
                                onChange={(e) => setEditQty(Math.max(1, Number(e.target.value) || 1))}
                                style={{ width: "6.4rem" }}
                              />
                              {needsTodaySplit(p.instrument) && (
                                <>
                                  <span>口径</span>
                                  <select
                                    value={editOffset}
                                    onChange={(e) =>
                                      setEditOffset(e.target.value as CloseOffset | "")
                                    }
                                  >
                                    <option value="">自动（先平今）</option>
                                    <option value="close_today">平今</option>
                                    <option value="close_yesterday">平昨</option>
                                  </select>
                                </>
                              )}
                              <button
                                className="cell-btn"
                                onClick={() => submitPanel(p)}
                                disabled={!canTrade || available <= 0}
                              >
                                提交平仓
                              </button>
                            </>
                          )}
                          {editKind === "reverse" && (
                            <>
                              <span>反手手数</span>
                              <input
                                type="number"
                                min={1}
                                max={Math.max(1, available)}
                                value={editQty}
                                onChange={(e) => setEditQty(Math.max(1, Number(e.target.value) || 1))}
                                style={{ width: "6.4rem" }}
                              />
                              <button
                                className="cell-btn"
                                onClick={() => submitPanel(p)}
                                disabled={!canTrade || available <= 0}
                              >
                                提交反手
                              </button>
                            </>
                          )}
                          {editKind === "stop" && (
                            <>
                              <span>止损</span>
                              <input
                                type="number"
                                min={0}
                                value={stopForm.stop_loss_ticks}
                                onChange={(e) =>
                                  setStopForm({
                                    ...stopForm,
                                    stop_loss_ticks: Math.max(0, Number(e.target.value) || 0),
                                  })
                                }
                                style={{ width: "5.6rem" }}
                              />
                              <span>止盈</span>
                              <input
                                type="number"
                                min={0}
                                value={stopForm.take_profit_ticks}
                                onChange={(e) =>
                                  setStopForm({
                                    ...stopForm,
                                    take_profit_ticks: Math.max(0, Number(e.target.value) || 0),
                                  })
                                }
                                style={{ width: "5.6rem" }}
                              />
                              <span>移动</span>
                              <input
                                type="number"
                                min={0}
                                value={stopForm.trailing_ticks}
                                onChange={(e) =>
                                  setStopForm({
                                    ...stopForm,
                                    trailing_ticks: Math.max(0, Number(e.target.value) || 0),
                                  })
                                }
                                style={{ width: "5.6rem" }}
                              />
                              <span className="muted">tick</span>
                              <button
                                className="cell-btn"
                                onClick={() => submitPanel(p)}
                                disabled={!canTrade}
                              >
                                保存
                              </button>
                              <button
                                className="cell-btn"
                                onClick={() => {
                                  const cleared = {
                                    stop_loss_ticks: 0,
                                    take_profit_ticks: 0,
                                    trailing_ticks: 0,
                                  };
                                  onSetStop?.(p, cleared);
                                  setEditing(null);
                                }}
                                disabled={!canTrade}
                              >
                                清除
                              </button>
                            </>
                          )}
                          <button className="cell-btn" onClick={() => setEditing(null)}>
                            取消
                          </button>
                        </div>
                      </td>
                    </tr>
                  )}
                </Fragment>
              );
            })}
          </tbody>
        </table>
      </div>
    </>
  );
}
