import { useCallback, useEffect, useState } from "react";
import { api } from "../api";
import { AccountMatrix } from "../components/AccountMatrix";
import { errorText, pct, yuan } from "../format";
import { Card, Empty, ErrorBanner, PageLoading } from "../ui";
import type {
  AggregateSnapshot,
  GlobalRiskStatus,
  GroupOrderState,
  GroupProgress,
  SessionSummary,
} from "../types";

const POLL_MS = 4000;

const GROUP_STATE_TEXT: Record<GroupOrderState, string> = {
  pending: "待发",
  working: "执行中",
  filled: "全部成交",
  partial: "部分成交",
  cancelled: "已撤",
  rejected: "被拒",
  mixed: "混合终态",
};

const RULE_TEXT: Record<string, string> = {
  rate: "报单速率",
  margin: "保证金占用",
  daily_loss: "当日亏损",
  group_budget: "父单预算",
};

const ratioTone = (value: number): "" | "warn" | "danger" =>
  value >= 80 ? "danger" : value >= 60 ? "warn" : "";

interface LimitRowProps {
  label: string;
  used: number;
  limit: number;
  text: string;
}

/** 一条全局闸规则：进度条 + 实际值/阈值，阈值 0 表示该规则关闭。 */
function LimitRow({ label, used, limit, text }: LimitRowProps) {
  const ratio = limit > 0 ? (used / limit) * 100 : 0;
  const tone = limit > 0 ? ratioTone(ratio) : "off";
  return (
    <div className="gate-row">
      <span className="gate-label">{label}</span>
      <span className={`gate-track ${tone}`.trim()}>
        <i style={{ width: `${Math.min(100, Math.max(0, ratio))}%` }} />
      </span>
      <span className="gate-val">{text}</span>
    </div>
  );
}

/**
 * 总览驾驶舱：多账户 PB 的首屏。
 * 上方是组合层 KPI，下方把「单账户」「L2 闸门」「父单执行」三块并置，
 * 让「组合 → 账户 → 指令」的层级关系在一屏内可读。
 */
export default function OverviewPage({ onNavigate }: { onNavigate: (key: string) => void }) {
  const [agg, setAgg] = useState<AggregateSnapshot | null>(null);
  const [risk, setRisk] = useState<GlobalRiskStatus | null>(null);
  const [groups, setGroups] = useState<GroupProgress[]>([]);
  const [sessions, setSessions] = useState<SessionSummary[]>([]);
  const [error, setError] = useState("");
  const [loading, setLoading] = useState(true);
  const [updatedAt, setUpdatedAt] = useState("");

  const load = useCallback(async () => {
    try {
      const [nextAgg, nextRisk, nextGroups, nextSessions] = await Promise.all([
        api.aggregateSnapshot(),
        api.globalRiskStatus(),
        api.groupOrders(),
        api.listSessions(),
      ]);
      setAgg(nextAgg);
      setRisk(nextRisk);
      setGroups(nextGroups);
      setSessions(nextSessions);
      setError("");
      setUpdatedAt(new Date().toLocaleTimeString("zh-CN", { hour12: false }));
    } catch (e) {
      setError(errorText(e));
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void load();
    const timer = window.setInterval(load, POLL_MS);
    return () => window.clearInterval(timer);
  }, [load]);

  if (!agg) {
    return loading ? <PageLoading /> : <Empty text="尚未取到账户聚合数据" />;
  }

  const limits = risk?.limits;
  const online = agg.accounts.filter((a) => a.running).length;
  const groupLotsUsed = risk?.groups.reduce((max, g) => Math.max(max, g.lots), 0) ?? 0;
  const trips = [...(risk?.trips ?? [])].reverse().slice(0, 4);
  const openGroups = groups.filter((g) => g.state === "working" || g.state === "pending" || g.state === "partial");
  const pnlTone = agg.pnl > 0 ? "up" : agg.pnl < 0 ? "down" : "";
  const gateOn = Boolean(
    limits &&
      (limits.max_orders_per_sec > 0 ||
        limits.max_gross_margin_pct > 0 ||
        limits.max_daily_loss > 0 ||
        limits.max_group_lots > 0),
  );

  return (
    <>
      <div className="page-head">
        <div>
          <h1>总览</h1>
          <p>
            跨账户权益、保证金占用与全局风控的实时视图。
            {online}/{agg.accounts.length} 个会话在线，{openGroups.length} 张父单在执行。
          </p>
        </div>
        <div className="row">
          <span className="ov-updated mono">
            {updatedAt ? `更新于 ${updatedAt}` : "同步中…"}
          </span>
          <span className={`tag ${gateOn ? "warn" : ""}`.trim()}>
            L2 全局闸 {gateOn ? "已启用" : "全部关闭"}
          </span>
          <button className="ghost small-btn" onClick={() => void load()}>
            刷新
          </button>
          <button className="small-btn" onClick={() => onNavigate("desk")}>
            进入交易执行
          </button>
        </div>
      </div>

      {error && <ErrorBanner message={error} onClose={() => setError("")} />}

      {agg.accounts.length === 0 && (
        <div className="ov-hint" role="status">
          <span>
            还没有接入任何账户。先在账户页添加行情源与交易前置，账户矩阵、保证金占用与 L2 闸门会自动汇总到这里。
          </span>
          <button className="small-btn" onClick={() => onNavigate("account")}>
            去添加账户
          </button>
        </div>
      )}

      <section className="ov-kpis" aria-label="组合层指标">
        <div className="ov-kpi">
          <span className="ov-kpi-label">全账户权益</span>
          <span className="ov-kpi-value">¥ {yuan(agg.equity)}</span>
          <span className="ov-kpi-foot">
            可用 <b>{yuan(agg.available)}</b>
          </span>
        </div>
        <div className="ov-kpi">
          <span className="ov-kpi-label">当日盈亏</span>
          <span className={`ov-kpi-value ${pnlTone}`.trim()}>¥ {yuan(agg.pnl)}</span>
          <span className="ov-kpi-foot">
            保证金 <b>{yuan(agg.margin)}</b>
          </span>
        </div>
        <div className="ov-kpi">
          <span className="ov-kpi-label">保证金占用率</span>
          <span className={`ov-kpi-value ${ratioTone(agg.risk_ratio_pct)}`.trim()}>
            {pct(agg.risk_ratio_pct, 1)}
          </span>
          <span className={`strip-bar ${ratioTone(agg.risk_ratio_pct)}`.trim()}>
            <i style={{ width: `${Math.min(100, Math.max(0, agg.risk_ratio_pct))}%` }} />
          </span>
        </div>
        <div className="ov-kpi">
          <span className="ov-kpi-label">净 / 总持仓</span>
          <span className="ov-kpi-value">
            {agg.net_lots} <small>/ {agg.gross_lots} 手</small>
          </span>
          <span className="ov-kpi-foot">
            账户 <b>{agg.accounts.length}</b> 户 · 在线 <b>{online}</b>
          </span>
        </div>
      </section>

      <div className="ov-grid">
        <Card
          title="账户矩阵"
          subtitle="权益、保证金与持仓按账户对齐；表尾为组合合计"
          flush
          actions={
            <button className="ghost small-btn" onClick={() => onNavigate("account")}>
              打开账户页
            </button>
          }
        >
          <AccountMatrix aggregate={agg} sessions={sessions} />
        </Card>

        <Card
          title="全局风控 L2"
          subtitle="跨账户闸门：任一规则触发即拦截，并记入合规流水"
          actions={
            <button className="ghost small-btn" onClick={() => onNavigate("risk")}>
              风控设置
            </button>
          }
        >
          <div className="gate-list">
            <LimitRow
              label="报单速率"
              used={risk?.orders_last_sec ?? 0}
              limit={limits?.max_orders_per_sec ?? 0}
              text={
                limits && limits.max_orders_per_sec > 0
                  ? `${risk?.orders_last_sec ?? 0} / ${limits.max_orders_per_sec} 笔每秒`
                  : "未启用"
              }
            />
            <LimitRow
              label="保证金占用"
              used={agg.risk_ratio_pct}
              limit={limits?.max_gross_margin_pct ?? 0}
              text={
                limits && limits.max_gross_margin_pct > 0
                  ? `${pct(agg.risk_ratio_pct, 1)} / ${pct(limits.max_gross_margin_pct, 0)}`
                  : "未启用"
              }
            />
            <LimitRow
              label="当日亏损"
              used={risk?.exposure.daily_loss ?? 0}
              limit={limits?.max_daily_loss ?? 0}
              text={
                limits && limits.max_daily_loss > 0
                  ? `¥ ${yuan(risk?.exposure.daily_loss)} / ${yuan(limits.max_daily_loss)}`
                  : "未启用"
              }
            />
            <LimitRow
              label="父单预算"
              used={groupLotsUsed}
              limit={limits?.max_group_lots ?? 0}
              text={
                limits && limits.max_group_lots > 0
                  ? `${groupLotsUsed} / ${limits.max_group_lots} 手`
                  : "未启用"
              }
            />
          </div>
          <div className="gate-foot">
            <span>近 4 次拦截</span>
            <span className="mono">{risk?.trips.length ?? 0} 条累计</span>
          </div>
          {trips.length === 0 ? (
            <Empty text="暂无拦截记录" />
          ) : (
            <div className="table-wrap">
              <table>
                <thead>
                  <tr>
                    <th scope="col">时间</th>
                    <th scope="col">规则</th>
                    <th scope="col">详情</th>
                  </tr>
                </thead>
                <tbody>
                  {trips.map((trip, index) => (
                    <tr key={`${trip.at}-${index}`}>
                      <td className="mono">{trip.at.slice(11, 19)}</td>
                      <td>
                        <span className="tag warn">{RULE_TEXT[trip.rule] ?? trip.rule}</span>
                      </td>
                      <td title={trip.detail}>{trip.detail}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}
        </Card>
      </div>

      <Card
        title="群组父单"
        subtitle="一张父单拆到多账户执行；进度按已成交手数归集"
        flush
        actions={
          <button className="ghost small-btn" onClick={() => onNavigate("desk")}>
            去下群组单
          </button>
        }
      >
        {groups.length === 0 ? (
          <Empty text="本进程内还没有群组父单" />
        ) : (
          <div className="table-wrap">
            <table>
              <thead>
                <tr>
                  <th scope="col">父单标签</th>
                  <th scope="col">状态</th>
                  <th scope="col">成交进度</th>
                  <th scope="col" className="num">子单</th>
                  <th scope="col" className="num">被拒</th>
                  <th scope="col" className="num">手数</th>
                </tr>
              </thead>
              <tbody>
                {groups.map((g) => {
                  const ratio = g.total_qty > 0 ? (g.filled_qty / g.total_qty) * 100 : 0;
                  return (
                    <tr key={g.group_tag}>
                      <td className="mono">{g.group_tag}</td>
                      <td>
                        <span
                          className={`tag ${g.state === "filled" ? "ok" : g.state === "rejected" || g.state === "mixed" ? "bad" : ""}`.trim()}
                        >
                          {GROUP_STATE_TEXT[g.state]}
                        </span>
                      </td>
                      <td>
                        <div className="group-progress">
                          <span className="group-progress-track">
                            <i style={{ width: `${Math.min(100, Math.max(0, ratio))}%` }} />
                          </span>
                          <span className="mono">{ratio.toFixed(0)}%</span>
                        </div>
                      </td>
                      <td className="num">{g.children.length}</td>
                      <td className="num">{g.rejected.length}</td>
                      <td className="num">
                        {g.filled_qty} / {g.total_qty}
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
        )}
      </Card>
    </>
  );
}
