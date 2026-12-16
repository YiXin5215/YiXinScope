import { useState } from "react";
import { money, num } from "../../format";
import { Empty } from "../../ui";
import type { CancelScope, InstrumentSpec, Order, Trade } from "../../types";
import { ACTIVE_STATUS, STATUS_TEXT, offsetText, toneOf } from "./shared";

const TYPE_TEXT: Record<string, string> = {
  limit: "限价",
  market: "市价",
  stop: "条件市价",
  stop_limit: "条件限价",
  fak: "FAK",
  fok: "FOK",
};

/** 委托表：状态、成交进度与撤单/改价；传入 `onBatchCancel` 时额外提供批量撤单。 */
export function OrdersTable({
  orders,
  canTrade,
  onCancel,
  onModify,
  onBatchCancel,
  batchInstrument,
  toPrice,
  specOf,
}: {
  orders: Order[];
  canTrade: boolean;
  onCancel: (id: number) => void;
  /** 改价：限价单撤单重发，条件单改触发价（传入价格单位：元）。 */
  onModify?: (id: number, instrument: string, price: number) => void;
  /** 批量撤单回调：传入时显示勾选列与「撤选中 / 撤本合约 / 撤全部」。 */
  onBatchCancel?: (scope: CancelScope) => void;
  /** 「撤本合约」的目标合约；为空时该按钮禁用。 */
  batchInstrument?: string | null;
  toPrice: (instrument: string, ticks: number | null) => number | null;
  /** 合约规格：用于在代码后展示行情数据模块返回的名称。 */
  specOf?: (instrument: string) => InstrumentSpec | undefined;
}) {
  const [editId, setEditId] = useState<number | null>(null);
  const [editPrice, setEditPrice] = useState("");
  // 勾选集：只用于「撤选中」，提交后立即清空。
  const [picked, setPicked] = useState<number[]>([]);
  if (orders.length === 0) return <Empty text="暂无委托" />;
  const activeIds = orders.filter((o) => ACTIVE_STATUS.has(o.status)).map((o) => o.id);
  const pickedActive = picked.filter((id) => activeIds.includes(id));
  const allPicked = activeIds.length > 0 && pickedActive.length === activeIds.length;

  const togglePick = (id: number, on: boolean) =>
    setPicked((prev) => (on ? [...new Set([...prev, id])] : prev.filter((x) => x !== id)));

  const runBatch = (scope: CancelScope) => {
    setPicked([]);
    onBatchCancel?.(scope);
  };

  return (
    <>
      {onBatchCancel && (
        <div className="orders-batch">
          <button
            className="small-btn"
            disabled={!canTrade || pickedActive.length === 0}
            onClick={() => runBatch({ selected: pickedActive })}
            title="只撤勾选的活动委托（部撤）"
          >
            撤选中（{pickedActive.length}）
          </button>
          <button
            className="small-btn"
            disabled={!canTrade || !batchInstrument}
            onClick={() => batchInstrument && runBatch({ instrument: batchInstrument })}
            title={batchInstrument ? `撤销 ${batchInstrument} 的全部活动委托` : "先选择合约"}
          >
            撤本合约
          </button>
          <button
            className="small-btn danger"
            disabled={!canTrade || activeIds.length === 0}
            onClick={() => {
              if (!window.confirm("撤销全部活动委托？\n不会平持仓，也不停止开仓。")) return;
              runBatch("all");
            }}
            title="撤销全部活动委托（不停开仓，停开仓请用急停）"
          >
            撤全部
          </button>
          <span className="muted small">
            活动委托 {activeIds.length} 笔 · 撞每秒/每日撤单上限会中止并提示分批
          </span>
        </div>
      )}
      <div className="table-wrap">
      <table>
        <thead>
          <tr>
            {onBatchCancel && (
              <th scope="col">
                <input
                  type="checkbox"
                  aria-label="全选活动委托"
                  checked={allPicked}
                  onChange={(e) =>
                    setPicked(e.target.checked ? [...activeIds] : [])
                  }
                />
              </th>
            )}
            <th scope="col">单号</th>
            <th scope="col">时间</th>
            <th scope="col">合约</th>
            <th scope="col">方向</th>
            <th scope="col">开平</th>
            <th scope="col">类型</th>
            <th scope="col">价格</th>
            <th scope="col">数量</th>
            <th scope="col">成交</th>
            <th scope="col">状态</th>
            <th scope="col">说明</th>
            <th scope="col">操作</th>
          </tr>
        </thead>
        <tbody>
          {[...orders]
            .sort((a, b) => b.id - a.id)
            .map((o) => (
              <tr key={o.id}>
                {onBatchCancel && (
                  <td>
                    <input
                      type="checkbox"
                      aria-label={`选中委托 ${o.id}`}
                      disabled={!ACTIVE_STATUS.has(o.status)}
                      checked={picked.includes(o.id)}
                      onChange={(e) => togglePick(o.id, e.target.checked)}
                    />
                  </td>
                )}
                <td>{o.id}</td>
                <td className="mono muted">{o.created_at.slice(11)}</td>
                <td>
                  <span className="mono">{o.request.instrument}</span>
                  {specOf?.(o.request.instrument) && (
                    <span className="muted small"> · {specOf(o.request.instrument)!.name}</span>
                  )}
                </td>
                <td className={o.request.direction === "buy" ? "up" : "down"}>
                  {o.request.direction === "buy" ? "买" : "卖"}
                </td>
                <td>{offsetText[o.request.offset] ?? o.request.offset}</td>
                <td>{TYPE_TEXT[o.request.order_type] ?? o.request.order_type}</td>
                <td>
                  {o.request.stop_price !== null
                    ? `触发 ${num(toPrice(o.request.instrument, o.request.stop_price) ?? 0, 2)}`
                    : o.request.price === null
                      ? "市价"
                      : num(toPrice(o.request.instrument, o.request.price) ?? 0, 2)}
                </td>
                <td>{o.request.qty}</td>
                <td>{o.filled_qty}</td>
                <td>
                  <span className={`status-chip ${o.status}`}>{STATUS_TEXT[o.status] ?? o.status}</span>
                </td>
                <td className="muted">{o.message ?? ""}</td>
                <td>
                  {editId === o.id ? (
                    <span className="row-actions">
                      <input
                        autoFocus
                        inputMode="decimal"
                        value={editPrice}
                        onChange={(e) => setEditPrice(e.target.value)}
                        aria-label="新价格"
                        style={{ width: "5.2rem" }}
                      />
                      <button
                        className="cell-btn"
                        onClick={() => {
                          // 手输价格吸附到最小变动价位网格：toPrice(1) 即一个 tick。
                          const tick = toPrice(o.request.instrument, 1) ?? 0;
                          let px = Number(editPrice);
                          if (px > 0 && tick > 0) px = Number((Math.round(px / tick) * tick).toFixed(6));
                          if (px > 0) onModify?.(o.id, o.request.instrument, px);
                          setEditId(null);
                        }}
                      >
                        确认
                      </button>
                      <button className="cell-btn" onClick={() => setEditId(null)}>
                        取消
                      </button>
                    </span>
                  ) : (
                    <span className="row-actions">
                      <button
                        className="cell-btn"
                        onClick={() => onCancel(o.id)}
                        disabled={!canTrade || !ACTIVE_STATUS.has(o.status)}
                      >
                        撤单
                      </button>
                      {onModify && o.request.order_type !== "market" && (
                        <button
                          className="cell-btn"
                          disabled={!canTrade || !ACTIVE_STATUS.has(o.status)}
                          title={
                            o.request.stop_price !== null
                              ? "修改条件单触发价"
                              : "改价（撤单重发）"
                          }
                          onClick={() => {
                            const base = o.request.stop_price ?? o.request.price;
                            setEditId(o.id);
                            setEditPrice(
                              String(toPrice(o.request.instrument, base) ?? base ?? 0),
                            );
                          }}
                        >
                          改价
                        </button>
                      )}
                    </span>
                  )}
                </td>
              </tr>
            ))}
        </tbody>
      </table>
      </div>
    </>
  );
}

/** 成交表：逐笔成交与平仓盈亏。 */
export function TradesTable({
  trades,
  toPrice,
  specOf,
}: {
  trades: Trade[];
  toPrice: (instrument: string, ticks: number | null) => number | null;
  /** 合约规格：用于在代码后展示行情数据模块返回的名称。 */
  specOf?: (instrument: string) => InstrumentSpec | undefined;
}) {
  if (trades.length === 0) return <Empty text="暂无成交" />;
  return (
    <div className="table-wrap">
      <table>
        <thead>
          <tr>
            <th scope="col">时间</th>
            <th scope="col">合约</th>
            <th scope="col">方向</th>
            <th scope="col">开平</th>
            <th scope="col">价格</th>
            <th scope="col">手数</th>
            <th scope="col">手续费</th>
            <th scope="col">平仓盈亏</th>
          </tr>
        </thead>
        <tbody>
          {[...trades].reverse().map((t) => (
            <tr key={t.id}>
              <td className="mono">{t.ts}</td>
              <td>
                <span className="mono">{t.instrument}</span>
                {specOf?.(t.instrument) && (
                  <span className="muted small"> · {specOf(t.instrument)!.name}</span>
                )}
              </td>
              <td className={t.direction === "buy" ? "up" : "down"}>
                {t.direction === "buy" ? "买" : "卖"}
              </td>
              <td>{offsetText[t.offset] ?? t.offset}</td>
              <td>{num(toPrice(t.instrument, t.price) ?? 0, 2)}</td>
              <td>{t.qty}</td>
              <td>{money(t.commission)}</td>
              <td className={t.realized_pnl === 0 ? "" : toneOf(t.realized_pnl)}>
                {t.offset === "open" ? "-" : money(t.realized_pnl)}
              </td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}
