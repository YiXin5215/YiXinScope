import { useCallback, useEffect, useMemo, useState } from "react";

import { api } from "../api";
import { PositionsTable } from "./Trading";
import { errorText, money } from "../format";
import type { InstrumentSpec, StoredPositionSnapshot } from "../types";
import { Card, Empty, ErrorBanner } from "../ui";

/** 持仓历史：会话停止后回看最近快照并按日导出；随交易页一起展示。 */
export function PositionHistory({ instruments }: { instruments: InstrumentSpec[] }) {
  const [accounts, setAccounts] = useState<string[]>(["模拟盘"]);
  const [account, setAccount] = useState("模拟盘");
  const [latest, setLatest] = useState<StoredPositionSnapshot | null>(null);
  const [history, setHistory] = useState<StoredPositionSnapshot[]>([]);
  const [preview, setPreview] = useState<StoredPositionSnapshot | null>(null);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    void (async () => {
      try {
        const list = await api.listAccounts();
        const names = list.map((a) => a.name).filter(Boolean);
        setAccounts(["模拟盘", ...names.filter((name) => name !== "模拟盘")]);
      } catch {
        // 未配置账户时只展示模拟盘入口。
      }
      try {
        const snap = await api.tradingSnapshot();
        if (snap.account_name) setAccount(snap.account_name);
      } catch {
        // 无交易会话时保持默认账户。
      }
    })();
  }, []);

  const refresh = useCallback(async () => {
    setBusy(true);
    setError("");
    try {
      const [latestSnap, list] = await Promise.all([
        api.latestPositionSnapshot(account),
        api.listPositionSnapshots(account, 30),
      ]);
      setLatest(latestSnap);
      setHistory(list);
      setPreview(latestSnap);
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  }, [account]);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  const shown = preview ?? latest;
  const specOf = useMemo(() => (id: string) => instruments.find((s) => s.id === id), [instruments]);

  const sumQty = (snap: StoredPositionSnapshot) =>
    snap.positions.reduce((n, p) => n + p.today_qty + p.yesterday_qty, 0);
  const sumMargin = (snap: StoredPositionSnapshot) =>
    snap.positions.reduce((n, p) => n + p.margin, 0);

  const exportCsv = () => {
    if (!shown) return;
    const header = [
      "时间",
      "交易日",
      "账户",
      "模式",
      "合约",
      "方向",
      "今仓",
      "昨仓",
      "均价",
      "浮动盈亏(元)",
      "保证金(元)",
    ];
    const rows = shown.positions.map((p) => [
      shown.ts.replace("T", " "),
      shown.trading_day ?? "",
      shown.account_name,
      shown.mode,
      p.instrument,
      p.side === "long" ? "多" : "空",
      p.today_qty,
      p.yesterday_qty,
      p.avg_price,
      p.float_pnl === undefined ? "" : (p.float_pnl / 100).toFixed(2),
      (p.margin / 100).toFixed(2),
    ]);
    const csv = [header, ...rows]
      .map((cols) => cols.map((c) => `"${String(c).replace(/"/g, '""')}"`).join(","))
      .join("\r\n");
    const blob = new Blob(["\ufeff" + csv], { type: "text/csv;charset=utf-8" });
    const url = URL.createObjectURL(blob);
    const a = document.createElement("a");
    const stamp = (shown.trading_day ?? shown.ts.slice(0, 10)).replace(/-/g, "");
    a.href = url;
    a.download = `positions-${shown.account_name.replace(/[\\/:*?"<>|]/g, "_")}-${stamp}.csv`;
    a.click();
    URL.revokeObjectURL(url);
  };

  return (
    <>
      {error && <ErrorBanner message={error} onClose={() => setError("")} />}

      <div className="grid">
        <Card
          title="持仓历史"
          subtitle={
            shown
              ? `最近快照 ${shown.ts.replace("T", " ")} · 交易日 ${shown.trading_day ?? "-"} · ${shown.mode}`
              : "尚未保存过持仓快照"
          }
          actions={
            <div className="row gap">
              <select value={account} onChange={(e) => setAccount(e.target.value)} aria-label="选择账户">
                {accounts.map((name) => (
                  <option key={name} value={name}>
                    {name}
                  </option>
                ))}
              </select>
              <button className="ghost small-btn" onClick={() => void refresh()} disabled={busy}>
                {busy ? "刷新中…" : "刷新"}
              </button>
              <button className="ghost small-btn" onClick={exportCsv} disabled={!shown}>
                导出 CSV
              </button>
            </div>
          }
          flush
        >
          {shown ? (
            <>
              <div className="row gap" style={{ padding: "0.64rem 0.96rem" }}>
                <span>
                  动态权益 <b>{money(shown.account.equity)}</b>
                </span>
                <span>
                  可用 <b>{money(shown.account.available)}</b>
                </span>
                <span>
                  持仓 <b>{sumQty(shown)}</b> 手
                </span>
                <span>
                  保证金 <b>{money(sumMargin(shown))}</b>
                </span>
              </div>
              <PositionsTable
                positions={shown.positions}
                lastPrices={{}}
                specOf={specOf}
                canTrade={false}
                account={shown.account}
                readOnly
              />
            </>
          ) : (
            <Empty text="没有持仓快照" />
          )}
        </Card>

        <Card title="历史快照" subtitle="按交易日倒序，最近 30 条" flush>
          {history.length === 0 ? (
            <Empty text="没有历史快照" />
          ) : (
            <div className="table-wrap">
              <table>
                <thead>
                  <tr>
                    <th scope="col">时间</th>
                    <th scope="col">交易日</th>
                    <th scope="col">持仓数</th>
                    <th scope="col">总手数</th>
                    <th scope="col">保证金</th>
                    <th scope="col">动态权益</th>
                    <th scope="col">操作</th>
                  </tr>
                </thead>
                <tbody>
                  {history.map((snap, i) => (
                    <tr key={`${snap.ts}-${i}`}>
                      <td>{snap.ts.replace("T", " ")}</td>
                      <td>{snap.trading_day ?? "-"}</td>
                      <td>{snap.positions.length}</td>
                      <td>{sumQty(snap)}</td>
                      <td>{money(sumMargin(snap))}</td>
                      <td>{money(snap.account.equity)}</td>
                      <td>
                        <button className="cell-btn" onClick={() => setPreview(snap)}>
                          查看
                        </button>
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}
        </Card>
      </div>
    </>
  );
}
