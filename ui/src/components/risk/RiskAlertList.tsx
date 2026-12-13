import { useMemo, useState } from "react";
import type { AlertCode, AlertLevel, RiskAlert } from "../../types";
import { Empty, Tabs } from "../../ui";

/**
 * 风控告警流水：`RiskMonitor` 的完整历史（后端保留最近 200 条）。
 *
 * 交易台顶部的账户条只挂 15 分钟内的最新一条；一旦超时或刷新页面，
 * 用户就再也看不到那条告警，等于风险事件没有留痕。这里按时间倒序全量展示。
 */

const CODE_TEXT: Record<AlertCode, string> = {
  margin_usage_warning: "保证金占用预警",
  margin_usage_critical: "保证金占用危险",
  daily_loss_warning: "日内亏损预警",
  gross_exposure_high: "总敞口过高",
  product_concentration_high: "品种集中度",
  sector_concentration_high: "板块集中度",
  order_count_warning: "报单笔数预警",
  cancel_count_warning: "撤单笔数预警",
  total_count_warning: "报撤合计预警",
  duplicate_order_warning: "重复指令预警",
  group_margin_high: "组合保证金超限",
  group_exposure_high: "组合敞口超限",
};

const LEVEL_TEXT: Record<AlertLevel, string> = {
  info: "提示",
  warning: "预警",
  critical: "危险",
};

/** NaiveDateTime 序列化成 `YYYY-MM-DDTHH:MM:SS[.fff]`，直接切串避免时区二次换算。 */
function stampOf(ts: string): { day: string; clock: string } {
  const clock = /(\d{2}:\d{2}:\d{2})/.exec(ts)?.[1] ?? ts;
  return { day: ts.slice(5, 10), clock };
}

export function RiskAlertList({ alerts }: { alerts: RiskAlert[] }) {
  const [filter, setFilter] = useState<"all" | "critical">("all");

  // 后端按时间正序追加，展示倒序：最近一次风险事件排在最上面。
  const ordered = useMemo(() => [...alerts].reverse(), [alerts]);
  const shown = useMemo(
    () => (filter === "critical" ? ordered.filter((a) => a.level === "critical") : ordered),
    [ordered, filter],
  );

  // 按类型统计：同一类告警有冷却去重，计数即「实际报警次数」，比逐条翻更直观。
  const stats = useMemo(() => {
    const counts = new Map<AlertCode, number>();
    for (const a of ordered) counts.set(a.code, (counts.get(a.code) ?? 0) + 1);
    return [...counts.entries()].sort((a, b) => b[1] - a[1]);
  }, [ordered]);

  if (alerts.length === 0) {
    return <Empty text="本次会话尚未产生风控告警" />;
  }

  const latest = ordered[0];
  const latestAt = stampOf(latest.ts);

  return (
    <>
      <div className="risk-alert-chips">
        {stats.map(([code, count]) => (
          <span
            key={code}
            className={`risk-chip ${
              alerts.some((a) => a.code === code && a.level === "critical") ? "critical" : "warn"
            }`}
          >
            {CODE_TEXT[code]}
            <b className="mono">{count}</b>
          </span>
        ))}
        <span className="risk-chip plain">
          最近一次
          <b className="mono">
            {latestAt.day} {latestAt.clock}
          </b>
        </span>
      </div>

      <Tabs
        value={filter}
        onChange={setFilter}
        items={[
          { key: "all", label: `全部 ${alerts.length}` },
          {
            key: "critical",
            label: `仅危险 ${alerts.filter((a) => a.level === "critical").length}`,
          },
        ]}
      />

      {shown.length === 0 ? (
        <Empty text="没有危险级告警" />
      ) : (
        <ul className="risk-alert-list scroll">
          {shown.map((a, i) => {
            const { day, clock } = stampOf(a.ts);
            return (
              <li key={`${a.ts}-${a.code}-${i}`} className={`risk-alert-row ${a.level}`}>
                <span className="risk-alert-time mono">
                  {day} {clock}
                </span>
                <span className={`risk-alert-level ${a.level}`}>{LEVEL_TEXT[a.level]}</span>
                <span className="risk-alert-code">{CODE_TEXT[a.code]}</span>
                <span className="risk-alert-msg" title={a.message}>
                  {a.message}
                </span>
              </li>
            );
          })}
        </ul>
      )}

      <p className="muted small">
        告警按类型冷却去重（同类型在冷却窗口内只记一次），后端最多保留 200 条；
        服务重启后历史清空，持久留痕请看运行日志。
      </p>
    </>
  );
}