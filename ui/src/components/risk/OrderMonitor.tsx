import type { RiskStats } from "../../types";
import { Empty } from "../../ui";

/**
 * 报撤单笔数监测：监管测试「报撤单笔数监测 / 阈值设置及预警」的取证面。
 *
 * 数据全部来自后端 `LiveSnapshot.risk_stats`（与限流判据同源），前端不自行累加；
 * 达到预警线标黄、达到上限标红，截图即可证明「达到或超过阈值会给予警示」。
 */
export function OrderMonitor({ stats }: { stats?: RiskStats | null }) {
  if (
    !stats ||
    (!stats.day &&
      stats.orders_today === 0 &&
      stats.cancels_today === 0 &&
      stats.requests_today === 0)
  ) {
    return <Empty text="会话尚未产生报单，暂无统计（启动会话并下单后自动出现）" />;
  }

  const orderLine = warnLine(stats.max_orders_per_day, stats.order_warn_pct);
  const cancelLine = warnLine(stats.max_cancels_per_day, stats.cancel_warn_pct);
  const totalLine = warnLine(stats.max_requests_per_day, stats.total_warn_pct);

  const rows: RowSpec[] = [
    {
      label: "合计",
      today: stats.requests_today,
      lastMin: stats.orders_last_min + stats.cancels_last_min,
      lastHour: stats.orders_last_hour + stats.cancels_last_hour,
      limit: stats.max_requests_per_day,
      warnAt: totalLine,
      last: laterOf(stats.last_order_ts, stats.last_cancel_ts),
    },
    {
      label: "报单",
      today: stats.orders_today,
      lastMin: stats.orders_last_min,
      lastHour: stats.orders_last_hour,
      limit: stats.max_orders_per_day,
      warnAt: orderLine,
      last: stats.last_order_ts,
    },
    {
      label: "撤单",
      today: stats.cancels_today,
      lastMin: stats.cancels_last_min,
      lastHour: stats.cancels_last_hour,
      limit: stats.max_cancels_per_day,
      warnAt: cancelLine,
      last: stats.last_cancel_ts,
    },
    {
      label: "报单被拒",
      today: stats.rejected_today,
      lastMin: null,
      lastHour: null,
      limit: null,
      warnAt: null,
      last: null,
    },
    {
      label: "撤单被拒",
      today: stats.cancel_rejected_today,
      lastMin: null,
      lastHour: null,
      limit: null,
      warnAt: null,
      last: null,
    },
    {
      label: "重复报单",
      today: stats.dup_orders_today,
      lastMin: null,
      lastHour: null,
      limit: null,
      warnAt: null,
      last: null,
    },
    {
      label: "重复撤单",
      today: stats.dup_cancels_today,
      lastMin: null,
      lastHour: null,
      limit: null,
      warnAt: null,
      last: null,
    },
  ];

  return (
    <>
      <div className="table-wrap">
        <table>
          <thead>
            <tr>
              <th scope="col">指标</th>
              <th scope="col">今日</th>
              <th scope="col">近 1 分钟</th>
              <th scope="col">近 1 小时</th>
              <th scope="col">上限</th>
              <th scope="col">使用率</th>
              <th scope="col">最近时刻</th>
            </tr>
          </thead>
          <tbody>
            {rows.map((row) => {
              const usage = row.limit ? row.today / row.limit : null;
              const tone =
                usage === null
                  ? ""
                  : row.limit !== null && row.today >= row.limit
                    ? "monitor-over"
                    : row.warnAt !== null && row.today >= row.warnAt
                      ? "monitor-alert"
                      : "";
              return (
                <tr key={row.label}>
                  <td>{row.label}</td>
                  <td className={`mono ${tone}`}>{row.today}</td>
                  <td className="mono muted">{row.lastMin ?? "-"}</td>
                  <td className="mono muted">{row.lastHour ?? "-"}</td>
                  <td className="mono muted">{row.limit ?? "-"}</td>
                  <td className={`mono ${tone}`}>
                    {usage === null ? "-" : `${(usage * 100).toFixed(1)}%`}
                  </td>
                  <td className="mono muted">{clockOf(row.last)}</td>
                </tr>
              );
            })}
          </tbody>
        </table>
      </div>
      {stats.by_instrument.length > 0 && (
        <div className="table-wrap">
          <table>
            <thead>
              <tr>
                <th scope="col">合约</th>
                <th scope="col">报单</th>
                <th scope="col">撤单</th>
                <th scope="col">合计</th>
              </tr>
            </thead>
            <tbody>
              {stats.by_instrument.map((item) => (
                <tr key={item.instrument}>
                  <td className="mono">{item.instrument}</td>
                  <td className="mono">{item.orders_today}</td>
                  <td className="mono">{item.cancels_today}</td>
                  <td className="mono">{item.orders_today + item.cancels_today}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
      <p className="muted small">
        日报单上限 {stats.max_orders_per_day || "不限"} 笔（预警线 {orderLine ?? "-"}）· 日撤单上限{" "}
        {stats.max_cancels_per_day || "不限"} 笔（预警线 {cancelLine ?? "-"}）· 日合计上限{" "}
        {stats.max_requests_per_day || "不限"} 笔（预警线 {totalLine ?? "-"}）· 重复判定窗口{" "}
        {stats.dup_window_secs > 0 ? `${stats.dup_window_secs} 秒` : "已关闭"} · 统计交易日{" "}
        {stats.day ?? "未开盘"}。计数口径与本地限流、柜台频控同源，跨交易日自动清零。
      </p>
    </>
  );
}

type RowSpec = {
  label: string;
  today: number;
  lastMin: number | null;
  lastHour: number | null;
  limit: number | null;
  /** 预警线（`ceil(上限 × 比例)`）；null 表示未启用预警。 */
  warnAt: number | null;
  last: string | null;
};

/** 与后端 `RiskEngine::warn_line` 同算法：ceil(上限 × 比例)，至少 1 笔。 */
function warnLine(limit: number, pct: number): number | null {
  if (!limit || pct <= 0) return null;
  return Math.max(1, Math.ceil(limit * pct));
}

/** NaiveDateTime 序列化成 `YYYY-MM-DDTHH:MM:SS[.fff]`，只取时分秒。 */
function clockOf(ts: string | null | undefined): string {
  if (!ts) return "-";
  return /(\d{2}:\d{2}:\d{2})/.exec(ts)?.[1] ?? ts;
}

/** 两个 `YYYY-MM-DDTHH:MM:SS` 串可直接字典序比较，取较晚的一个。 */
function laterOf(a: string | null, b: string | null): string | null {
  if (!a) return b;
  if (!b) return a;
  return a >= b ? a : b;
}