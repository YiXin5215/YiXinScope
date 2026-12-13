import { useCallback, useEffect, useMemo, useState } from "react";
import { api } from "../../api";
import { errorText, num, yuan } from "../../format";
import type { InstrumentSpec, JournalArchive, OrderEvent, Trade } from "../../types";
import { Empty, ErrorBanner, Tabs } from "../../ui";
import { priceDigits } from "../../watchlist";
import { STATUS_TEXT, offsetText } from "./shared";

/**
 * 交易记录：读 `data/orders/<账户>/` 下的两份落盘归档。
 *
 * - 成交明细：`<账户>/<YYYYMMDD>.jsonl`（`TradeJournal`，按 TradeID 去重）
 * - 委托事件：`<账户>/journal/<YYYYMMDD>.jsonl`（`OrderJournal`，状态每次迁移一行）
 *
 * 交易台的「持仓与委托」只反映当前会话内存快照，停会话即丢；这里查的是
 * 跨会话可回看的时间线。两份归档都在盘上，会话未运行也能读。
 */

const TYPE_TEXT: Record<string, string> = {
  limit: "限价",
  market: "市价",
  stop: "条件",
  stop_limit: "条件限价",
  fak: "FAK",
  fok: "FOK",
};

const DIR_TEXT: Record<string, string> = { buy: "买", sell: "卖" };

/** 事件/成交时间是本地 `YYYY-MM-DDTHH:MM:SS`，直接切串避免时区二次换算。 */
const clockOf = (ts: string): string => /T(\d{2}:\d{2}:\d{2})/.exec(ts)?.[1] ?? ts;

export function OrderJournalPanel({
  instruments,
  currentAccount,
}: {
  instruments: InstrumentSpec[];
  /** 当前会话账户：仅作默认定位，仍可手动切换。 */
  currentAccount?: string | null;
}) {
  const [index, setIndex] = useState<JournalArchive[]>([]);
  const [account, setAccount] = useState("");
  const [day, setDay] = useState("");
  const [trades, setTrades] = useState<Trade[]>([]);
  const [events, setEvents] = useState<OrderEvent[]>([]);
  const [view, setView] = useState<"trades" | "orders">("trades");
  const [query, setQuery] = useState("");
  const [busy, setBusy] = useState(false);
  const [loaded, setLoaded] = useState(false);
  const [error, setError] = useState("");
  const [note, setNote] = useState("");

  const specOf = useMemo(() => new Map(instruments.map((s) => [s.id, s])), [instruments]);

  const refreshIndex = useCallback(async () => {
    setBusy(true);
    try {
      const list = await api.journalIndex();
      setIndex(list);
      setAccount((cur) => {
        const kept = list.find((a) => a.name === cur);
        if (kept) return kept.name;
        // 优先落到当前会话账户，否则取第一个（按名称升序）。
        const session = list.find((a) => a.name === currentAccount);
        return (session ?? list[0])?.name ?? "";
      });
      setError("");
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
      setLoaded(true);
    }
  }, [currentAccount]);

  useEffect(() => {
    void refreshIndex();
  }, [refreshIndex]);

  const days = useMemo(() => index.find((a) => a.name === account)?.days ?? [], [index, account]);

  // 切账户后日期回落到该账户最近一天；当前日期仍有效则保持不动。
  useEffect(() => {
    setDay((cur) => (days.includes(cur) ? cur : (days[0] ?? "")));
  }, [days]);

  const load = useCallback(async () => {
    if (!account || !day) {
      setTrades([]);
      setEvents([]);
      return;
    }
    setBusy(true);
    try {
      // 两份归档并行拉：任何一侧缺失都只影响自己的表，不影响页面可用性。
      const [tr, ev] = await Promise.all([
        api.tradeJournal(account, day),
        api.orderJournal(account, day),
      ]);
      setTrades(tr);
      setEvents(ev);
      // 默认落在有数据的一侧：只做了委托事件（如全部被拒）时不必手动切页签。
      setView((cur) => (tr.length === 0 && ev.length > 0 ? "orders" : cur));
      setError("");
    } catch (e) {
      setError(errorText(e));
      setTrades([]);
      setEvents([]);
    } finally {
      setBusy(false);
    }
  }, [account, day]);

  useEffect(() => {
    void load();
  }, [load]);

  /** 导出当前账户当天的 CSV 到 `output/`，返回路径写进提示条。 */
  const exportCsv = async (kind: "trade" | "order") => {
    if (!account || !day) return;
    setBusy(true);
    setError("");
    setNote("");
    try {
      const path =
        kind === "trade"
          ? await api.tradeJournalExport(account, day)
          : await api.orderJournalExport(account, day);
      setNote(`已导出${kind === "trade" ? "成交明细" : "委托事件"}：${path}`);
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };

  // 两份归档都按时间正序落盘，展示一律倒序：最近一次变化在最上面。
  const tradeRows = useMemo(() => [...trades].reverse(), [trades]);
  const eventRows = useMemo(() => [...events].reverse(), [events]);

  const tradeStats = useMemo(() => {
    let lots = 0;
    let commission = 0;
    let realized = 0;
    for (const t of trades) {
      lots += t.qty;
      commission += t.commission;
      realized += t.realized_pnl;
    }
    return { lots, commission, realized };
  }, [trades]);

  const eventStats = useMemo(() => {
    let filled = 0;
    let canceled = 0;
    let rejected = 0;
    for (const e of events) {
      if (e.status === "filled") filled += 1;
      else if (e.status === "canceled") canceled += 1;
      else if (e.status === "rejected") rejected += 1;
    }
    return { filled, canceled, rejected };
  }, [events]);

  const kw = query.trim().toLowerCase();
  const hit = (instrument: string, ...extra: (string | null)[]): boolean =>
    !kw ||
    instrument.toLowerCase().includes(kw) ||
    extra.some((v) => v !== null && v.toLowerCase().includes(kw));

  const shownTrades = useMemo(
    () => tradeRows.filter((t) => hit(t.instrument, t.id.trim(), String(t.order_id), t.combo)),
    [tradeRows, kw],
  );
  const shownEvents = useMemo(
    () => eventRows.filter((e) => hit(e.instrument, e.order_ref, String(e.order_id), e.combo)),
    [eventRows, kw],
  );

  /** 归档里的价格是 tick 数，展示要乘合约的 tick_size。 */
  const priceText = (ticks: number | null, instrument: string): string => {
    if (ticks === null) return "-";
    const spec = specOf.get(instrument);
    if (!spec) return num(ticks, 0);
    return (ticks * spec.tick_size).toFixed(priceDigits(spec.tick_size));
  };

  if (loaded && index.length === 0) {
    return (
      <Empty text="还没有交易归档：跑一次模拟盘或实盘会话并产生委托后，记录会写到 data/orders/<账户>/" />
    );
  }

  return (
    <>
      {error && <ErrorBanner message={error} onClose={() => setError("")} />}
      {note && (
        <div className="banner ok">
          <span>{note}</span>
          <button className="link" onClick={() => setNote("")}>
            关闭
          </button>
        </div>
      )}

      <div className="journal-toolbar">
        <label className="field">
          <span className="field-label">账户</span>
          <select value={account} onChange={(e) => setAccount(e.target.value)}>
            {index.map((a) => (
              <option key={a.name} value={a.name}>
                {a.name}（{a.days.length} 天）
              </option>
            ))}
          </select>
        </label>
        <label className="field">
          <span className="field-label">交易日</span>
          <select value={day} onChange={(e) => setDay(e.target.value)}>
            {days.map((d) => (
              <option key={d} value={d}>
                {d}
              </option>
            ))}
          </select>
        </label>
        <label className="field">
          <span className="field-label">检索</span>
          <input
            value={query}
            placeholder="合约 / 单号 / 组合"
            onChange={(e) => setQuery(e.target.value)}
          />
        </label>
        <button className="ghost" onClick={() => void refreshIndex()} disabled={busy}>
          {busy ? "读取中…" : "刷新"}
        </button>
        <button
          className="ghost"
          disabled={busy || !account || !day}
          onClick={() => void exportCsv("trade")}
        >
          导出成交 CSV
        </button>
        <button
          className="ghost"
          disabled={busy || !account || !day}
          onClick={() => void exportCsv("order")}
        >
          导出委托 CSV
        </button>
      </div>

      <Tabs
        value={view}
        onChange={setView}
        items={[
          { key: "trades", label: `成交明细 ${trades.length}` },
          { key: "orders", label: `委托事件 ${events.length}` },
        ]}
      />

      {view === "trades" ? (
        <>
          <div className="row gap wrap">
            <span className="tag">成交 {trades.length} 笔</span>
            <span className="tag">合计 {tradeStats.lots} 手</span>
            <span className="tag">手续费 {yuan(tradeStats.commission)}</span>
            <span className={`tag ${tradeStats.realized > 0 ? "up" : tradeStats.realized < 0 ? "down" : ""}`}>
              平仓盈亏 {yuan(tradeStats.realized)}
            </span>
            {shownTrades.length !== trades.length && (
              <span className="tag">筛选后 {shownTrades.length}</span>
            )}
          </div>

          {shownTrades.length === 0 ? (
            <Empty text={trades.length === 0 ? "该交易日没有成交" : "没有匹配的成交"} />
          ) : (
            <div className="table-wrap">
              <table>
                <thead>
                  <tr>
                    <th scope="col">时间</th>
                    <th scope="col">成交号</th>
                    <th scope="col">合约</th>
                    <th scope="col">方向</th>
                    <th scope="col">开平</th>
                    <th scope="col">成交价</th>
                    <th scope="col">手数</th>
                    <th scope="col">手续费</th>
                    <th scope="col">平仓盈亏</th>
                    <th scope="col">组合</th>
                  </tr>
                </thead>
                <tbody>
                  {shownTrades.map((t, i) => (
                    <tr key={`${t.id}-${i}`}>
                      <td className="mono">{clockOf(t.ts)}</td>
                      <td className="mono" title={`委托单号 ${t.order_id}`}>
                        {t.id.trim()}
                      </td>
                      <td>
                        <span className="mono">{t.instrument}</span>
                        {specOf.get(t.instrument) && (
                          <span className="muted small"> · {specOf.get(t.instrument)!.name}</span>
                        )}
                      </td>
                      <td>{DIR_TEXT[t.direction] ?? t.direction}</td>
                      <td>{offsetText[t.offset] ?? t.offset}</td>
                      <td className="mono">{priceText(t.price, t.instrument)}</td>
                      <td className="mono">{t.qty}</td>
                      <td className="mono">{yuan(t.commission)}</td>
                      <td className={`mono ${t.realized_pnl > 0 ? "up" : t.realized_pnl < 0 ? "down" : ""}`}>
                        {t.realized_pnl === 0 ? "-" : yuan(t.realized_pnl)}
                      </td>
                      <td className="muted small">{t.combo ?? ""}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}
        </>
      ) : (
        <>
          <div className="row gap wrap">
            <span className="tag">状态事件 {events.length}</span>
            <span className="tag up">成交 {eventStats.filled}</span>
            <span className="tag">撤单 {eventStats.canceled}</span>
            <span className="tag warn">拒单 {eventStats.rejected}</span>
            {shownEvents.length !== events.length && (
              <span className="tag">筛选后 {shownEvents.length}</span>
            )}
          </div>

          {shownEvents.length === 0 ? (
            <Empty text={events.length === 0 ? "该交易日没有委托事件" : "没有匹配的委托"} />
          ) : (
            <div className="table-wrap">
              <table>
                <thead>
                  <tr>
                    <th scope="col">时间</th>
                    <th scope="col">单号</th>
                    <th scope="col">合约</th>
                    <th scope="col">方向</th>
                    <th scope="col">开平</th>
                    <th scope="col">类型</th>
                    <th scope="col">委托价</th>
                    <th scope="col">手数</th>
                    <th scope="col">状态</th>
                    <th scope="col">成交</th>
                    <th scope="col">成交均价</th>
                    <th scope="col">备注</th>
                  </tr>
                </thead>
                <tbody>
                  {shownEvents.map((e, i) => (
                    <tr
                      key={`${e.ts}-${e.order_id}-${e.status}-${i}`}
                      className={e.status === "rejected" ? "row-rejected" : ""}
                    >
                      <td className="mono">{clockOf(e.ts)}</td>
                      <td className="mono" title={`本地单号 ${e.order_id}`}>
                        {e.order_ref || e.order_id}
                      </td>
                      <td>
                        <span className="mono">{e.instrument}</span>
                        {specOf.get(e.instrument) && (
                          <span className="muted small"> · {specOf.get(e.instrument)!.name}</span>
                        )}
                      </td>
                      <td>{DIR_TEXT[e.direction] ?? e.direction}</td>
                      <td>{offsetText[e.offset] ?? e.offset}</td>
                      <td>{TYPE_TEXT[e.order_type] ?? e.order_type}</td>
                      <td className="mono">{priceText(e.price, e.instrument)}</td>
                      <td className="mono">{e.qty}</td>
                      <td>
                        <span className={`status-chip ${e.status}`}>
                          {STATUS_TEXT[e.status] ?? e.status}
                        </span>
                      </td>
                      <td className="mono">
                        {e.filled_qty}
                        {e.qty > 0 && e.filled_qty < e.qty ? `/${e.qty}` : ""}
                      </td>
                      <td className="mono">{priceText(e.avg_fill_price, e.instrument)}</td>
                      <td className="muted small" title={e.message ?? ""}>
                        {e.combo ? `[${e.combo}] ` : ""}
                        {e.message ?? ""}
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}
        </>
      )}

      <p className="muted small">
        价格由归档的 tick 数按合约规格换算；成交按 TradeID 去重，委托事件记录的是本地观测时刻，
        用于复盘足够，不作为结算依据。
      </p>
    </>
  );
}