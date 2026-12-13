import { useEffect, useState } from "react";
import { api } from "../api";
import { compact, pct, yuan } from "../format";
import type { AggregateSnapshot, GlobalRiskStatus } from "../types";

const POLL_MS = 3000;

/** 占用率分级：60% 提示、80% 告警，与风控页 L2 阈值口径一致。 */
const ratioTone = (pctValue: number): "" | "warn" | "danger" =>
  pctValue >= 80 ? "danger" : pctValue >= 60 ? "warn" : "";

/**
 * 全局风险带：常驻在所有页面顶部，把「跨账户敞口」做成第一等公民。
 * 每个格子都可点击跳转到对应工作面，避免用户为了看一眼总权益而切页。
 */
export function GlobalRibbon({ onNavigate }: { onNavigate: (key: string) => void }) {
  const [agg, setAgg] = useState<AggregateSnapshot | null>(null);
  const [risk, setRisk] = useState<GlobalRiskStatus | null>(null);

  useEffect(() => {
    let alive = true;
    const load = async () => {
      try {
        const [nextAgg, nextRisk] = await Promise.all([
          api.aggregateSnapshot(),
          api.globalRiskStatus(),
        ]);
        if (!alive) return;
        setAgg(nextAgg);
        setRisk(nextRisk);
      } catch {
        // 后端未就绪（未登录/启动中）时保留上一帧，不打断操作。
      }
    };
    void load();
    const timer = window.setInterval(load, POLL_MS);
    return () => {
      alive = false;
      window.clearInterval(timer);
    };
  }, []);

  const accounts = agg?.accounts ?? [];
  const online = accounts.filter((a) => a.running).length;
  const ratio = agg?.risk_ratio_pct ?? 0;
  const limitLoss = risk?.limits.max_daily_loss ?? 0;
  const dailyLoss = risk?.exposure.daily_loss ?? 0;
  const lossRatio = limitLoss > 0 ? (dailyLoss / limitLoss) * 100 : 0;
  const gateOn = Boolean(
    risk &&
      (risk.limits.max_orders_per_sec > 0 ||
        risk.limits.max_gross_margin_pct > 0 ||
        risk.limits.max_daily_loss > 0 ||
        risk.limits.max_group_lots > 0),
  );

  const pnlTone = (agg?.pnl ?? 0) > 0 ? "up" : (agg?.pnl ?? 0) < 0 ? "down" : "";

  // 后端尚未返回时用「—」而非 0：0 元权益会被误读成「账户已归零」。
  const aggReady = agg !== null;
  const riskReady = risk !== null;

  return (
    <div className="global-strip" role="group" aria-label="全账户实时概况">
      <button
        className="strip-cell"
        onClick={() => onNavigate("account")}
        title="查看账户矩阵"
        aria-label={`账户在线 ${aggReady ? `${online}/${accounts.length}` : "未就绪"}，打开账户矩阵`}
      >
        <span className="strip-label">
          账户在线
          <i
            className={`live-dot ${aggReady && online > 0 ? "on" : ""}`.trim()}
            aria-hidden="true"
          />
        </span>
        <span className="strip-value">
          {aggReady ? `${online}/${accounts.length}` : "—"}
        </span>
        <span className="strip-note">
          {!aggReady
            ? "正在同步会话"
            : accounts.length === 0
              ? "尚未接入会话"
              : `模拟 ${accounts.filter((a) => a.mode === "paper").length} · 实盘 ${accounts.filter((a) => a.mode === "ctp").length}`}
        </span>
      </button>

      <button
        className="strip-cell"
        onClick={() => onNavigate("account")}
        title="查看全账户权益"
        aria-label="全账户权益，打开账户矩阵"
      >
        <span className="strip-label">全账户权益</span>
        <span className="strip-value">
          {aggReady ? `¥ ${compact(agg.equity / 100)}` : "—"}
        </span>
        <span className="strip-note">
          {aggReady ? `当日盈亏 ${yuan(agg.pnl)}` : "等待聚合数据"}
        </span>
      </button>

      <button
        className="strip-cell"
        onClick={() => onNavigate("risk")}
        title="查看组合风控"
        aria-label="保证金占用率，打开组合风控"
      >
        <span className="strip-label">保证金占用</span>
        <span className={`strip-value ${aggReady ? ratioTone(ratio) : ""}`.trim()}>
          {aggReady ? pct(ratio, 1) : "—"}
        </span>
        <span className={`strip-bar ${aggReady ? ratioTone(ratio) : ""}`.trim()}>
          <i style={{ width: `${aggReady ? Math.min(100, Math.max(0, ratio)) : 0}%` }} />
        </span>
      </button>

      <button
        className="strip-cell"
        onClick={() => onNavigate("risk")}
        title="查看全局日亏损上限"
        aria-label="当日亏损与上限，打开组合风控"
      >
        <span className="strip-label">当日亏损</span>
        <span className={`strip-value ${riskReady && lossRatio >= 80 ? "warn" : ""}`.trim()}>
          {riskReady ? `¥ ${yuan(dailyLoss)}` : "—"}
        </span>
        <span className="strip-note">
          {!riskReady ? "等待风控快照" : limitLoss > 0 ? `上限 ¥ ${yuan(limitLoss)}` : "上限未启用"}
        </span>
      </button>

      <button
        className="strip-cell"
        onClick={() => onNavigate("account")}
        title="查看持仓分布"
        aria-label="净持仓与总持仓，打开账户矩阵"
      >
        <span className="strip-label">净 / 总持仓</span>
        <span className={`strip-value ${pnlTone}`.trim()}>
          {aggReady ? `${agg.net_lots} / ${agg.gross_lots}` : "—"}
        </span>
        <span className="strip-note">
          {aggReady ? `手 · 保证金 ¥ ${compact(agg.margin / 100)}` : "等待聚合数据"}
        </span>
      </button>

      <button
        className="strip-cell"
        onClick={() => onNavigate("risk")}
        title="查看全局风控拦截记录"
        aria-label="L2 全局闸状态，打开组合风控"
      >
        <span className="strip-label">L2 全局闸</span>
        <span className={`strip-value ${riskReady && gateOn ? "warn" : ""}`.trim()}>
          {riskReady ? (gateOn ? "已启用" : "全部关闭") : "—"}
        </span>
        <span className="strip-note">
          {riskReady
            ? `拦截 ${risk.trips.length} 次 · 报单 ${risk.orders_last_sec}/s`
            : "等待风控快照"}
        </span>
      </button>
    </div>
  );
}
