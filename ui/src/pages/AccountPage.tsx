import { useEffect, useState } from "react";
import { api } from "../api";
import { AccountMatrix } from "../components/AccountMatrix";
import { GroupOrderPanel } from "../components/GroupOrderPanel";
import { OrderJournalPanel } from "../components/trading/OrderJournalPanel";
import { SessionsPanel } from "../components/SessionsPanel";
import {
  AccountStrip,
  EquityCostPanel,
  ReconcilePanel,
  SESSION_TEXT,
} from "../components/Trading";
import { PositionHistory } from "../components/PositionHistory";
import { useLiveSession } from "../hooks/useLiveSession";
import { errorText, money } from "../format";
import type {
  AggregateSnapshot,
  InstrumentSpec,
  ReconcileReport,
  SessionSummary,
} from "../types";
import { Card, Empty, ErrorBanner, Tabs } from "../ui";

/** 页内分区：净值与归因、交易记录、对账与持仓、多账户会话、群组下单；各区块常驻，切换不丢筛选状态。 */
type Zone = "matrix" | "overview" | "journal" | "history" | "sessions" | "group";

/** 账户：资金、净值归因、交易记录、柜台对账与持仓历史；风险指标与告警在风控页，下单与启停在交易台。 */
export default function AccountPage({
  source,
  onPickSource,
  instruments,
}: {
  /** 右上角行情源，行情与交易统一使用；undefined 表示仅本地数据。 */
  source?: string;
  onPickSource?: () => void;
  instruments: InstrumentSpec[];
}) {
  const { snap, running, sessionMode, gateway, error, setError, isCtp, accountView } =
    useLiveSession(source || null);
  const [reconcile, setReconcile] = useState<ReconcileReport | null>(null);
  const [reconciling, setReconciling] = useState(false);
  const [zone, setZone] = useState<Zone>("matrix");
  const [agg, setAgg] = useState<AggregateSnapshot | null>(null);
  const [sessionList, setSessionList] = useState<SessionSummary[]>([]);

  // 账户矩阵只在当前分区可见：切到别处就停轮询，避免空转。
  useEffect(() => {
    if (zone !== "matrix") return;
    let alive = true;
    const load = async () => {
      try {
        const [nextAgg, nextSessions] = await Promise.all([
          api.aggregateSnapshot(),
          api.listSessions(),
        ]);
        if (!alive) return;
        setAgg(nextAgg);
        setSessionList(nextSessions);
      } catch {
        // 后端未就绪时保持上一帧。
      }
    };
    void load();
    const timer = window.setInterval(load, 3000);
    return () => {
      alive = false;
      window.clearInterval(timer);
    };
  }, [zone]);

  const runReconcile = async () => {
    setReconciling(true);
    setError("");
    try {
      setReconcile(await api.reconcileNow(source || null));
    } catch (e) {
      setError(errorText(e));
    } finally {
      setReconciling(false);
    }
  };

  return (
    <>
      <div className="page-head">
        <div>
          <h1>账户矩阵</h1>
          <p>
            多账户 PB 主视图：账户矩阵、净值与成本归因、交易记录、柜台对账与持仓历史、会话分组与群组下单。
            实时风险指标与熔断在组合风控页；阈值在设置页的 [risk] / [monitor] 段调整。
          </p>
        </div>
        <div className="page-badges">
          <span className={`tag ${running ? "ok" : ""}`}>
            {running ? `运行中·${sessionMode === "ctp" ? "CTP" : "模拟盘"}` : "未运行"}
          </span>
          <span className="tag" title="资金条按柜台口径，风险指标按引擎账本">
            {isCtp ? "柜台账本" : "本地账本"}
          </span>
          <span className="tag" title="行情与交易统一使用右上角行情源">
            {source || "仅本地数据"}
          </span>
          {onPickSource && !running && (
            <button className="ghost" onClick={onPickSource} title="在右上角切换行情源">
              切换行情源
            </button>
          )}
        </div>
      </div>

      {error && <ErrorBanner message={error} onClose={() => setError("")} />}
      {isCtp && (
        <>
          {running && gateway?.health && gateway.health.state !== "ready" && (
            <div className="banner error">
              <span>
                柜台连接异常（{SESSION_TEXT[gateway.health.state]}），已暂停开仓
                {gateway.health.last_error ? `：${gateway.health.last_error}` : ""}
              </span>
            </div>
          )}
          {running && gateway?.health?.query_stale && (
            <div className="banner error">
              <span>柜台查询超时，资金/持仓数据可能过期，已暂停开仓</span>
            </div>
          )}
        </>
      )}

      <Card
        dense
        title="资金总览"
        subtitle={isCtp ? "柜台报送资金；冻结与手续费按成交流水累计" : "本地模拟账户簿"}
        actions={
          snap && (
            <span className="tag" title="日内亏损进度的分母基准（权益 − 日初权益）">
              日内基准·{money(snap.day_start_equity)}
            </span>
          )
        }
      >
        <AccountStrip
          layout="board"
          account={accountView}
          trades={snap?.trade_count}
          tradingDay={snap?.trading_day ?? gateway?.trading_day}
          halted={snap?.halted}
          haltReason={snap?.halt_reason}
          alerts={snap?.alerts}
          riskStats={snap?.risk_stats}
        />
      </Card>

      <div className="trading-tabsbar">
        <Tabs
          value={zone}
          onChange={setZone}
          items={[
            { key: "matrix", label: "账户矩阵" },
            { key: "overview", label: "净值与归因" },
            { key: "journal", label: "交易记录" },
            { key: "history", label: "对账与持仓" },
            { key: "sessions", label: "会话与行情组" },
            { key: "group", label: "群组下单" },
          ]}
        />
        <div className="trading-tabsbar-actions">
          <span className="tag" title="净值按交易日采样；成本拆分与品种贡献来自成交回报">
            口径·引擎账本
          </span>
        </div>
      </div>

      <div className="trading-zone-panel" hidden={zone !== "matrix"}>
        <Card
          dense
          flush
          title="账户矩阵"
          subtitle="所有已接入账户的权益、保证金与持仓；表尾为组合合计"
        >
          {agg ? (
            <AccountMatrix aggregate={agg} sessions={sessionList} />
          ) : (
            <Empty text="正在汇总账户数据…" />
          )}
        </Card>
      </div>

      <div className="trading-zone-panel" hidden={zone !== "overview"}>
        <Card
          dense
          title="实盘净值与成本归因"
          subtitle="按交易日采样 · 已实现与手续费来自成交回报"
        >
          <EquityCostPanel curve={snap?.equity_curve ?? []} costs={snap?.costs} />
        </Card>
      </div>

      <div className="trading-zone-panel" hidden={zone !== "journal"}>
        <Card
          dense
          title="交易记录"
          subtitle="读盘归档，会话未运行也可查；成交按 TradeID 去重，委托事件每次状态变化一行"
        >
          <OrderJournalPanel
            instruments={instruments}
            currentAccount={sessionMode === "paper" ? "模拟盘" : null}
          />
        </Card>
      </div>

      <div className="trading-zone-panel" hidden={zone !== "history"}>
        {isCtp && (
          <Card title="账本对账" subtitle="本地影子账本 vs 柜台真账本；只读比对，不自动改单">
            <ReconcilePanel
              report={reconcile}
              onRun={() => void runReconcile()}
              busy={reconciling}
              instruments={instruments}
            />
          </Card>
        )}
        <PositionHistory instruments={instruments} />
      </div>

      {zone === "sessions" && (
        <div className="trading-zone-panel">
          <SessionsPanel />
        </div>
      )}

      {zone === "group" && (
        <div className="trading-zone-panel">
          <GroupOrderPanel instruments={instruments} />
        </div>
      )}
    </>
  );
}
