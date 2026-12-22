import { useCallback, useEffect, useState } from "react";
import { api } from "../api";
import { OrderMonitor } from "../components/risk/OrderMonitor";
import { GlobalRiskPanel } from "../components/risk/GlobalRiskPanel";
import { RiskAlertList } from "../components/risk/RiskAlertList";
import { RiskMeters } from "../components/risk/RiskMeters";
import { ConnTimeline } from "../components/trading/ConnTimeline";
import { useLiveSession } from "../hooks/useLiveSession";
import type { InstrumentSpec, PortfolioVar } from "../types";
import { Card, Empty, ErrorBanner, Tabs } from "../ui";

/** 页内分区：风险监控、告警流水；切换不丢筛选状态。 */
type Zone = "risk" | "alerts";

/** 风控：实时风险指标、交易监测、风险度量与组合希腊字母、告警流水与连接监测；资金与净值归因在账户页。 */
export default function RiskPage({
  source,
  instruments,
}: {
  /** 右上角行情源，行情与交易统一使用；undefined 表示仅本地数据。 */
  source?: string;
  instruments: InstrumentSpec[];
}) {
  const { snap, running, gateway, error, setError, config, isCtp } = useLiveSession(source || null);
  const [zone, setZone] = useState<Zone>("risk");
  const [varData, setVarData] = useState<PortfolioVar | null>(null);
  const [varBusy, setVarBusy] = useState(false);

  const loadVar = useCallback(async () => {
    setVarBusy(true);
    try {
      setVarData(await api.portfolioVar(source || null));
    } catch {
      // 无会话/无持仓时后端返回空结果；网络类错误不打断页面。
    } finally {
      setVarBusy(false);
    }
  }, [source]);

  // 风险度量按需计算：只在「风险监控」区且会话运行时拉取，15 秒刷新。
  useEffect(() => {
    if (zone !== "risk" || !running) return;
    void loadVar();
    const timer = window.setInterval(() => void loadVar(), 15_000);
    return () => window.clearInterval(timer);
  }, [zone, running, loadVar]);

  const alerts = snap?.alerts ?? [];
  const criticalCount = alerts.filter((a) => a.level === "critical").length;

  return (
    <>
      <div className="page-head">
        <div>
          <h1>组合风控</h1>
          <p>
            实时风险仪表与熔断、报撤单监测、风险度量（VaR 与组合希腊字母）、告警流水与柜台连接监测。
            指标与熔断判据同源（引擎账本），阈值在设置页的 [risk] / [monitor] 段调整；资金与净值归因在账户页。
          </p>
        </div>
        <div className="page-badges">
          <span className={`tag ${running ? "ok" : ""}`}>{running ? "运行中" : "未运行"}</span>
          <span className={`tag ${snap?.halted ? "bad" : "ok"}`}>
            {snap?.halted ? "熔断中" : "风控正常"}
          </span>
          {alerts.length > 0 && (
            <span className={`tag ${criticalCount > 0 ? "bad" : "warn"}`}>
              告警 {alerts.length}
            </span>
          )}
          <span className="tag" title="行情与交易统一使用右上角行情源">
            {source || "仅本地数据"}
          </span>
        </div>
      </div>

      {error && <ErrorBanner message={error} onClose={() => setError("")} />}

      {/* 风险态势：页首直接回答「现在能不能开仓」，熔断时整条转红并给出原因。 */}
      <div
        className={`risk-status ${snap?.halted ? "halted" : ""}`}
        role="status"
        aria-live="polite"
      >
        <span className="risk-status-dot" aria-hidden="true" />
        <div className="risk-status-text">
          <strong>{snap?.halted ? "风控熔断中" : "风控正常"}</strong>
          <span>
            {snap?.halted
              ? snap.halt_reason || "开仓已暂停，平仓仍放行"
              : running
                ? "未触发熔断，开仓放行"
                : "会话未运行，以下为最后一次快照"}
          </span>
        </div>
        <div className="risk-status-meta">
          <span>
            告警 <b>{alerts.length}</b>
          </span>
          <span>
            危险 <b className={criticalCount > 0 ? "crit" : ""}>{criticalCount}</b>
          </span>
          <span>
            监控{" "}
            <b>{config?.monitor ? (config.monitor.enabled ? "开启" : "关闭") : "-"}</b>
          </span>
        </div>
      </div>

      <div className="trading-tabsbar">
        <Tabs
          value={zone}
          onChange={setZone}
          items={[
            { key: "risk", label: snap?.halted ? "风险监控 · 熔断" : "风险监控" },
            { key: "alerts", label: `告警流水 ${alerts.length}` },
          ]}
        />
        <div className="trading-tabsbar-actions">
          <span className="tag" title="阈值来自 app.toml 的 [risk] / [monitor]，改后需重启会话">
            阈值·app.toml
          </span>
        </div>
      </div>

      <div className="trading-zone-panel" hidden={zone !== "risk"}>
        <Card
          dense
          title="实时风险指标"
          subtitle="与熔断判据同源：分子分母均取引擎账本，阈值来自 app.toml 的 [monitor] / [risk]"
          actions={
            <span className="tag" title="保证金占用率 / 日内亏损进度 / 总名义敞口 / 品种集中度">
              四项判据
            </span>
          }
        >
          <RiskMeters
            ledger={snap}
            monitor={config?.monitor ?? null}
            risk={config?.risk ?? null}
            instruments={instruments}
          />
        </Card>
        <GlobalRiskPanel />
        <Card
          dense
          title="交易监测"
          subtitle={
            snap?.risk_stats
              ? `报单 ${snap.risk_stats.orders_today} 笔 · 撤单 ${snap.risk_stats.cancels_today} 笔 · 拒单 ${snap.risk_stats.rejected_today} 笔`
              : "启动会话并下单后出现"
          }
        >
          <OrderMonitor stats={snap?.risk_stats} />
        </Card>
        <Card
          dense
          title="风险度量（历史模拟 VaR）"
          subtitle="近 250 个交易日日收益率；缺日线数据的合约跳过并计入覆盖率"
          actions={
            <button className="ghost small-btn" disabled={varBusy} onClick={() => void loadVar()}>
              {varBusy ? "计算中…" : "刷新"}
            </button>
          }
        >
          {!varData || (varData.included === 0 && varData.skipped === 0) ? (
            <Empty text={running ? "暂无持仓或无日线数据" : "启动会话并持仓后计算"} />
          ) : (
            <>
              <div className="grid cols-4">
                <div className="stat">
                  <span className="stat-label">95% VaR</span>
                  <span className="stat-value down">{varData.var_95.toFixed(2)}</span>
                </div>
                <div className="stat">
                  <span className="stat-label">99% VaR</span>
                  <span className="stat-value down">{varData.var_99.toFixed(2)}</span>
                </div>
                <div className="stat">
                  <span className="stat-label">95% CVaR</span>
                  <span className="stat-value down">{varData.cvar_95.toFixed(2)}</span>
                </div>
                <div className="stat">
                  <span className="stat-label">组合市值</span>
                  <span className="stat-value">{varData.value.toFixed(2)}</span>
                </div>
              </div>
              <p className="muted small">
                覆盖 {varData.included} 个合约 · 跳过 {varData.skipped} 个 · {varData.days} 个共同交易日
                {varData.coverage < 0.8 && (
                  <strong className="down"> · 覆盖率 {Math.round(varData.coverage * 100)}%，低于 80%，结果仅供参考</strong>
                )}
              </p>
            </>
          )}
        </Card>
        <Card dense title="组合希腊字母" subtitle="按标的期货聚合：期权最新价反推 IV，缺价腿跳过并计数">
          {(snap?.portfolio_greeks ?? []).length === 0 ? (
            <Empty text="当前没有期权持仓" />
          ) : (
            <div className="table-wrap">
              <table>
                <thead>
                  <tr>
                    <th scope="col">标的</th>
                    <th scope="col">Delta 当量（手）</th>
                    <th scope="col">Gamma</th>
                    <th scope="col">Vega</th>
                    <th scope="col">Theta</th>
                    <th scope="col">腿数</th>
                    <th scope="col">跳过</th>
                  </tr>
                </thead>
                <tbody>
                  {(snap?.portfolio_greeks ?? []).map((g) => (
                    <tr key={g.underlying}>
                      <td className="mono">{g.underlying}</td>
                      <td className={g.delta_eq >= 0 ? "up" : "down"}>{g.delta_eq.toFixed(3)}</td>
                      <td>{g.gamma.toFixed(4)}</td>
                      <td>{g.vega.toFixed(2)}</td>
                      <td>{g.theta.toFixed(2)}</td>
                      <td>{g.legs}</td>
                      <td className={g.skipped > 0 ? "down" : ""}>
                        {g.skipped > 0 ? `${g.skipped} 腿缺价` : "0"}
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}
        </Card>
        {isCtp && (
          <Card
            dense
            title="连接监测"
            subtitle={
              gateway?.health
                ? `断开 ${gateway.health.disconnects} 次 · 重连 ${gateway.health.reconnects} 次 · ${gateway.health.events.length} 条事件`
                : "尚未建立柜台连接"
            }
          >
            <ConnTimeline events={gateway?.health?.events} logFile="logs/yixin-scope.log.*" />
          </Card>
        )}
      </div>

      <div className="trading-zone-panel" hidden={zone !== "alerts"}>
        <Card
          dense
          title="风控告警流水"
          subtitle={`${alerts.length} 条 · 危险 ${criticalCount} 条 · 按时间倒序`}
        >
          <RiskAlertList alerts={alerts} />
        </Card>
        <Card dense title="最近拒单" subtitle="下单成功后清空，仅反映最近一次本地校验/风控拒绝">
          {snap?.last_reject ? (
            <p className="mono">{snap.last_reject}</p>
          ) : (
            <Empty text="本次会话暂无拒单" />
          )}
        </Card>
      </div>
    </>
  );
}
