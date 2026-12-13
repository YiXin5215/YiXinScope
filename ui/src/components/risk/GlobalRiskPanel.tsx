import { useCallback, useEffect, useState } from "react";

import { api } from "../../api";
import { errorText, money, pct } from "../../format";
import type { GlobalRiskLimits, GlobalRiskStatus } from "../../types";
import { Card, Empty, ErrorBanner, Field } from "../../ui";

/** 阈值输入：日亏损以「元」编辑，提交时换算为分。 */
type Draft = {
  max_orders_per_sec: string;
  max_gross_margin_pct: string;
  max_daily_loss_yuan: string;
  max_group_lots: string;
};

const toDraft = (limits: GlobalRiskLimits): Draft => ({
  max_orders_per_sec: String(limits.max_orders_per_sec),
  max_gross_margin_pct: String(limits.max_gross_margin_pct),
  max_daily_loss_yuan: (limits.max_daily_loss / 100).toFixed(2),
  max_group_lots: String(limits.max_group_lots),
});

const fromDraft = (draft: Draft): GlobalRiskLimits => ({
  max_orders_per_sec: Math.max(0, Math.trunc(Number(draft.max_orders_per_sec) || 0)),
  max_gross_margin_pct: Math.max(0, Number(draft.max_gross_margin_pct) || 0),
  max_daily_loss: Math.round(Math.max(0, Number(draft.max_daily_loss_yuan) || 0) * 100),
  max_group_lots: Math.max(0, Math.trunc(Number(draft.max_group_lots) || 0)),
});

const RULE_TEXT: Record<string, string> = {
  rate: "报单频率",
  margin: "保证金占用率",
  daily_loss: "全局日亏损",
  group_budget: "单组预算",
};

/**
 * 全局风控（L2）：跨账户频率、保证金占用率、日亏损与单组预算。
 *
 * 阈值全为 0 表示该条规则关闭；账户级风控仍先判，全局闸只做跨账户约束。
 */
export function GlobalRiskPanel() {
  const [status, setStatus] = useState<GlobalRiskStatus | null>(null);
  const [draft, setDraft] = useState<Draft | null>(null);
  const [error, setError] = useState("");
  const [note, setNote] = useState("");
  const [busy, setBusy] = useState(false);

  const refresh = useCallback(async () => {
    try {
      const next = await api.globalRiskStatus();
      setStatus(next);
      setDraft((prev) => prev ?? toDraft(next.limits));
      setError("");
    } catch (e) {
      setError(errorText(e));
    }
  }, []);

  useEffect(() => {
    void refresh();
    const timer = window.setInterval(() => void refresh(), 5000);
    return () => window.clearInterval(timer);
  }, [refresh]);

  const save = async () => {
    if (!draft) return;
    setBusy(true);
    setError("");
    try {
      const next = await api.setGlobalRiskLimits(fromDraft(draft));
      setStatus(next);
      setDraft(toDraft(next.limits));
      setNote("全局阈值已更新（仅影响后续请求）");
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };

  const clearTrips = async () => {
    setBusy(true);
    setError("");
    try {
      setStatus(await api.clearGlobalRiskTrips());
      setNote("已清除全局拦截记录");
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };

  const flatten = async () => {
    if (!window.confirm("全局紧急全平：按市价平掉全部账户持仓，操作不可撤销。继续？")) return;
    const answer = window.prompt("请输入「全平」以确认：");
    if (answer?.trim() !== "全平") {
      setNote("已取消全局全平");
      return;
    }
    setBusy(true);
    setError("");
    try {
      const report = await api.globalFlattenAll();
      setNote(
        `全局全平：${report.accounts} 个账户提交 ${report.submitted.length} 笔${
          report.rejected > 0 ? `，被拒 ${report.rejected} 笔` : ""
        }${report.failed.length > 0 ? `；失败：${report.failed.join("；")}` : ""}`,
      );
      await refresh();
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };

  const exposure = status?.exposure;
  const enabled = status ? status.limits.max_orders_per_sec > 0 || status.limits.max_gross_margin_pct > 0 || status.limits.max_daily_loss > 0 || status.limits.max_group_lots > 0 : false;

  return (
    <>
      {error && <ErrorBanner message={error} onClose={() => setError("")} />}
      <Card
        dense
        title="全局风控（L2）"
        subtitle="跨账户约束：报单频率、保证金占用率、全局日亏损与单组预算；账户级风控仍先判"
        actions={
          <>
            <span className={`tag ${enabled ? "ok" : ""}`}>{enabled ? "已启用" : "未启用"}</span>
            <button className="ghost small-btn" onClick={() => void refresh()}>
              刷新
            </button>
          </>
        }
      >
        {!status || !draft ? (
          <Empty text="读取全局风控状态…" />
        ) : (
          <>
            <div className="row gap" style={{ alignItems: "flex-end", flexWrap: "wrap" }}>
              <Field label="报单/秒" hint="0 关闭">
                <input
                  type="number"
                  min={0}
                  value={draft.max_orders_per_sec}
                  onChange={(e) => setDraft({ ...draft, max_orders_per_sec: e.target.value })}
                />
              </Field>
              <Field label="保证金占用率上限" hint="%，0 关闭">
                <input
                  type="number"
                  min={0}
                  step={0.5}
                  value={draft.max_gross_margin_pct}
                  onChange={(e) => setDraft({ ...draft, max_gross_margin_pct: e.target.value })}
                />
              </Field>
              <Field label="全局日亏损上限" hint="元，0 关闭">
                <input
                  type="number"
                  min={0}
                  step={100}
                  value={draft.max_daily_loss_yuan}
                  onChange={(e) => setDraft({ ...draft, max_daily_loss_yuan: e.target.value })}
                />
              </Field>
              <Field label="单组手数预算" hint="手，0 关闭">
                <input
                  type="number"
                  min={0}
                  value={draft.max_group_lots}
                  onChange={(e) => setDraft({ ...draft, max_group_lots: e.target.value })}
                />
              </Field>
              <button className="primary" disabled={busy} onClick={() => void save()}>
                应用阈值
              </button>
              <button className="danger" disabled={busy} onClick={() => void flatten()}>
                全局全平
              </button>
            </div>

            <div className="hr" />

            <div className="grid cols-4">
              <div className="stat">
                <span className="stat-label">全账户权益</span>
                <span className="stat-value">{money(exposure?.equity ?? 0)}</span>
              </div>
              <div className="stat">
                <span className="stat-label">保证金占用率</span>
                <span className="stat-value">
                  {pct(
                    exposure && exposure.equity > 0
                      ? (exposure.margin / exposure.equity) * 100
                      : 0,
                  )}
                </span>
              </div>
              <div className="stat">
                <span className="stat-label">当日亏损</span>
                <span className={`stat-value ${(exposure?.daily_loss ?? 0) > 0 ? "down" : ""}`}>
                  {money(exposure?.daily_loss ?? 0)}
                </span>
              </div>
              <div className="stat">
                <span className="stat-label">最近 1 秒报单</span>
                <span className="stat-value">{status.orders_last_sec}</span>
              </div>
            </div>

            {status.groups.length > 0 && (
              <p className="muted small">
                组预算占用：
                {status.groups
                  .map((g) => `${g.group_tag} ${g.lots} 手`)
                  .join(" · ")}
              </p>
            )}

            <div className="row gap" style={{ alignItems: "center" }}>
              <span className="muted small">{note || "全局闸拦截只影响超限请求，不误伤已成交持仓。"}</span>
              <span className="session-spacer" />
              <button className="ghost small-btn" disabled={busy} onClick={() => void clearTrips()}>
                清除拦截记录
              </button>
            </div>

            <div className="table-wrap">
              <table>
                <thead>
                  <tr>
                    <th scope="col">时间</th>
                    <th scope="col">规则</th>
                    <th scope="col">父单</th>
                    <th scope="col">说明</th>
                  </tr>
                </thead>
                <tbody>
                  {status.trips.length === 0 ? (
                    <tr>
                      <td colSpan={4} className="muted small">
                        最近没有全局闸拦截
                      </td>
                    </tr>
                  ) : (
                    status.trips.map((t, i) => (
                      <tr key={`${t.at}-${i}`}>
                        <td className="mono">{t.at.replace("T", " ").slice(0, 19)}</td>
                        <td>{RULE_TEXT[t.rule] ?? t.rule}</td>
                        <td className="mono">{t.group_tag ?? "-"}</td>
                        <td className="muted small">{t.detail}</td>
                      </tr>
                    ))
                  )}
                </tbody>
              </table>
            </div>
          </>
        )}
      </Card>
    </>
  );
}
