import { useCallback, useEffect, useState } from "react";

import { api } from "../api";
import { errorText } from "../format";
import type { AccountSessionState, MdGroupInfo, SessionSummary } from "../types";
import { Card, Empty, ErrorBanner } from "../ui";

const STATE_TEXT: Record<AccountSessionState, string> = {
  connecting: "连接中",
  ready: "就绪",
  degraded: "降级",
  failed: "失败",
  stopped: "已停止",
};

const stateClass = (state: AccountSessionState): string =>
  state === "ready" ? "ok" : state === "degraded" || state === "failed" ? "down" : "";

/** 账户显示名：未绑定账户的主会话单独标注。 */
const displayName = (s: SessionSummary): string => s.account_name ?? s.account_id ?? "主会话";

/**
 * 会话与行情组：已接入的账户会话（含未运行）与共享行情连接。
 *
 * 行情组按「同一前置 + 同一经纪商」聚合，同组账户共用一条行情连接，
 * 主连账户登出后由组内其他账户接管，因此断开重连只影响组内推送。
 */
export function SessionsPanel() {
  const [sessions, setSessions] = useState<SessionSummary[]>([]);
  const [groups, setGroups] = useState<MdGroupInfo[]>([]);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);

  const refresh = useCallback(async () => {
    try {
      const [list, md] = await Promise.all([api.listSessions(), api.mdGroups()]);
      setSessions(list);
      setGroups(md);
      setError("");
    } catch (e) {
      setError(errorText(e));
    }
  }, []);

  useEffect(() => {
    void refresh();
    const timer = window.setInterval(() => void refresh(), 3000);
    return () => window.clearInterval(timer);
  }, [refresh]);

  const stopOne = async (s: SessionSummary) => {
    const name = displayName(s);
    if (!window.confirm(`停止账户「${name}」的交易会话？`)) return;
    setBusy(true);
    try {
      await api.stopTrading(s.account_id ?? null);
      await refresh();
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };

  const stopAll = async () => {
    if (!window.confirm("停止全部账户会话？各账户依次收尾，单个超时不影响其他账户。")) return;
    setBusy(true);
    try {
      const report = await api.stopAllTrading();
      setError(
        report.failed.length > 0
          ? `已停止 ${report.stopped} 个会话，收尾超时：${report.failed.join("、")}`
          : "",
      );
      await refresh();
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <>
      {error && <ErrorBanner message={error} onClose={() => setError("")} />}

      <Card
        dense
        title="账户会话"
        subtitle="已接入的会话（含未运行）；停止只影响所选账户，其余账户继续运行"
        actions={
          <div className="row gap">
            <button className="ghost small-btn" onClick={() => void refresh()}>
              刷新
            </button>
            <button className="ghost small-btn" onClick={() => void stopAll()} disabled={busy}>
              全部停止
            </button>
          </div>
        }
        flush
      >
        {sessions.length === 0 ? (
          <Empty text="没有已接入的会话" />
        ) : (
          <div className="table-wrap">
            <table>
              <thead>
                <tr>
                  <th scope="col">账户</th>
                  <th scope="col">模式</th>
                  <th scope="col">状态</th>
                  <th scope="col">运行</th>
                  <th scope="col">启动时间</th>
                  <th scope="col">订阅合约</th>
                  <th scope="col">操作</th>
                </tr>
              </thead>
              <tbody>
                {sessions.map((s) => (
                  <tr key={s.account_id ?? "primary"}>
                    <td>
                      <b>{displayName(s)}</b>
                      {s.account_name && s.account_id && s.account_id !== s.account_name && (
                        <span className="muted small">（{s.account_id}）</span>
                      )}
                    </td>
                    <td>{s.mode === "ctp" ? "实盘 CTP" : "模拟盘"}</td>
                    <td>
                      <span className={`tag ${stateClass(s.state)}`}>{STATE_TEXT[s.state]}</span>
                    </td>
                    <td>{s.running ? "是" : "否"}</td>
                    <td className="mono">{s.started_at.replace("T", " ").slice(0, 19)}</td>
                    <td>{s.subscribed}</td>
                    <td>
                      <button
                        className="cell-btn"
                        disabled={busy || !s.running}
                        onClick={() => void stopOne(s)}
                      >
                        停止
                      </button>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </Card>

      <Card
        dense
        title="行情分组"
        subtitle="同前置、同经纪商的账户共用一条行情连接；主连登出后由组内其他账户接管"
        flush
      >
        {groups.length === 0 ? (
          <Empty text="没有共享行情连接" />
        ) : (
          <div className="table-wrap">
            <table>
              <thead>
                <tr>
                  <th scope="col">前置</th>
                  <th scope="col">经纪商</th>
                  <th scope="col">模式</th>
                  <th scope="col">账户</th>
                  <th scope="col">主连</th>
                  <th scope="col">合约</th>
                  <th scope="col">重连</th>
                  <th scope="col">丢弃</th>
                </tr>
              </thead>
              <tbody>
                {groups.map((g) => (
                  <tr key={`${g.broker_id}-${g.fronts}`}>
                    <td className="mono">{g.fronts}</td>
                    <td>{g.broker_id}</td>
                    <td>
                      <span className={`tag ${g.production_mode ? "down" : ""}`}>
                        {g.production_mode ? "生产" : "评测"}
                      </span>
                    </td>
                    <td>{g.accounts.join("、") || "-"}</td>
                    <td>{g.donor ?? "-"}</td>
                    <td>{g.instruments}</td>
                    <td>{g.restarts}</td>
                    <td>{g.dropped}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </Card>
    </>
  );
}
