import { useMemo, useState } from "react";
import { yuan } from "../format";
import type { AccountSessionState, AggregateSnapshot, SessionSummary } from "../types";
import { Empty } from "../ui";

const STATE_TEXT: Record<AccountSessionState, string> = {
  connecting: "连接中",
  ready: "就绪",
  degraded: "降级",
  failed: "失败",
  stopped: "已停止",
};

const stateClass = (state: AccountSessionState): string =>
  state === "ready" ? "ok" : state === "degraded" || state === "failed" ? "bad" : "";

const ratioTone = (value: number): "" | "warn" | "danger" =>
  value >= 80 ? "danger" : value >= 60 ? "warn" : "";

type SortKey = "equity" | "margin" | "pnl";

const SORT_LABEL: Record<SortKey, string> = {
  equity: "权益",
  margin: "保证金",
  pnl: "盈亏",
};

/**
 * 账户矩阵：多账户 PB 的主视图，一屏对齐所有子账户的权益、保证金与持仓。
 * 表尾给出合计行，等于把「组合层面」与「单账户层面」放在同一张表里对照。
 */
export function AccountMatrix({
  aggregate,
  sessions,
}: {
  aggregate: AggregateSnapshot;
  sessions: SessionSummary[];
}) {
  // 默认按权益降序：资金体量最大的账户排在最前，符合 PB 的查看习惯。
  const [sort, setSort] = useState<{ key: SortKey; desc: boolean }>({
    key: "equity",
    desc: true,
  });

  const rows = useMemo(() => {
    const list = [...aggregate.accounts];
    list.sort((a, b) => (a[sort.key] - b[sort.key]) * (sort.desc ? -1 : 1));
    return list;
  }, [aggregate.accounts, sort]);

  if (aggregate.accounts.length === 0) {
    return <Empty text="还没有已接入的账户会话，先在账户页连接行情与交易前置" />;
  }

  const sessionOf = (account: string | null) =>
    sessions.find((s) => (s.account_id ?? null) === account);

  /** 可排序表头：再次点击同一列切换升降序。 */
  const sortTh = (key: SortKey) => {
    const active = sort.key === key;
    return (
      <th
        scope="col"
        className="num sortable"
        aria-sort={active ? (sort.desc ? "descending" : "ascending") : "none"}
      >
        <button
          type="button"
          className={`th-sort ${active ? "active" : ""}`.trim()}
          onClick={() =>
            setSort((current) =>
              current.key === key
                ? { key, desc: !current.desc }
                : { key, desc: true },
            )
          }
          title={`按${SORT_LABEL[key]}${active && sort.desc ? "升序" : "降序"}排列`}
        >
          {SORT_LABEL[key]}（元）
          <span className="th-arrow" aria-hidden="true">
            {active ? (sort.desc ? "↓" : "↑") : ""}
          </span>
        </button>
      </th>
    );
  };

  return (
    <div className="table-wrap">
      <table className="matrix" aria-label="账户矩阵">
        <thead>
          <tr>
            <th scope="col">账户</th>
            <th scope="col">模式</th>
            <th scope="col">会话</th>
            {sortTh("equity")}
            <th scope="col" className="num">可用（元）</th>
            {sortTh("margin")}
            <th scope="col">占用率</th>
            <th scope="col" className="num">净 / 总持仓</th>
            {sortTh("pnl")}
          </tr>
        </thead>
        <tbody>
          {rows.map((row) => {
            const session = sessionOf(row.account);
            const state = session?.state ?? row.state;
            const ratio = row.equity > 0 ? (row.margin / row.equity) * 100 : 0;
            const tone = ratioTone(ratio);
            return (
              <tr key={row.account ?? row.account_name ?? "main"} className={stateClass(state)}>
                <td>
                  <div className="cell-main">{row.account_name ?? "主会话"}</div>
                  {row.account && row.account_name && (
                    <div className="cell-sub mono">{row.account}</div>
                  )}
                </td>
                <td>{row.mode === "ctp" ? "实盘 CTP" : "模拟盘"}</td>
                <td>
                  <span className={`tag ${stateClass(state)}`.trim()}>{STATE_TEXT[state]}</span>
                </td>
                <td className="num">{yuan(row.equity)}</td>
                <td className="num">{yuan(row.available)}</td>
                <td className="num">{yuan(row.margin)}</td>
                <td>
                  <span className={`matrix-bar ${tone}`.trim()}>
                    <i style={{ width: `${Math.min(100, Math.max(0, ratio))}%` }} />
                  </span>
                  <span className="mono">{ratio.toFixed(1)}%</span>
                </td>
                <td className="num">
                  {row.net_lots} / {row.gross_lots}
                </td>
                <td className={`num ${row.pnl > 0 ? "up" : row.pnl < 0 ? "down" : ""}`}>
                  {yuan(row.pnl)}
                </td>
              </tr>
            );
          })}
        </tbody>
        <tfoot>
          <tr>
            <td colSpan={3}>合计 · {aggregate.accounts.length} 户</td>
            <td className="num">{yuan(aggregate.equity)}</td>
            <td className="num">{yuan(aggregate.available)}</td>
            <td className="num">{yuan(aggregate.margin)}</td>
            <td>
              <span className={`matrix-bar ${ratioTone(aggregate.risk_ratio_pct)}`.trim()}>
                <i
                  style={{
                    width: `${Math.min(100, Math.max(0, aggregate.risk_ratio_pct))}%`,
                  }}
                />
              </span>
              <span className="mono">{aggregate.risk_ratio_pct.toFixed(1)}%</span>
            </td>
            <td className="num">
              {aggregate.net_lots} / {aggregate.gross_lots}
            </td>
            <td
              className={`num ${aggregate.pnl > 0 ? "up" : aggregate.pnl < 0 ? "down" : ""}`}
            >
              {yuan(aggregate.pnl)}
            </td>
          </tr>
        </tfoot>
      </table>
    </div>
  );
}
