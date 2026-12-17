import type { ConnEvent } from "../../types";
import { Empty } from "../../ui";
import { SESSION_TEXT } from "./shared";

/**
 * 连接事件时间线：监管测试「系统连接异常监测」的取证面。
 *
 * 只需回答「何时连上、何时断开（原因）、何时重连成功」，所以按时间正序列出
 * 全部事件，时间用完整 `YYYY-MM-DD HH:MM:SS`（与报告要求的时间格式一致）。
 */
export function ConnTimeline({ events }: { events?: ConnEvent[] | null }) {
  if (!events || events.length === 0) {
    return <Empty text="本次进程尚未记录连接事件（启动 CTP 会话后出现）" />;
  }

  return (
    <>
      <div className="table-wrap">
        <table>
          <thead>
            <tr>
              <th scope="col">时间</th>
              <th scope="col">事件</th>
              <th scope="col">说明</th>
            </tr>
          </thead>
          <tbody>
            {[...events]
              .reverse()
              .slice(0, 20)
              .map((e, i) => (
                <tr key={`${e.ts}-${e.state}-${i}`}>
                  <td className="mono">{fullStamp(e.ts)}</td>
                  <td className={toneOf(e.state)}>{SESSION_TEXT[e.state] ?? e.state}</td>
                  <td className="muted">{e.detail ?? "-"}</td>
                </tr>
              ))}
          </tbody>
        </table>
      </div>
      <p className="muted small">
        共 {events.length} 条（最多保留 50 条，新的在上）。断开/重连的完整原因同时写入运行日志
        `logs/yixin-scope.log.*`。
      </p>
    </>
  );
}

/** `NaiveDateTime` 序列化为 `YYYY-MM-DDTHH:MM:SS[.fff]`：换空格、去毫秒。 */
export function fullStamp(ts: string | null | undefined): string {
  if (!ts) return "-";
  return ts.replace("T", " ").replace(/\.\d+$/, "");
}

/** 断开/重连用涨跌色区分，一眼看出异常区间。 */
function toneOf(state: ConnEvent["state"]): string {
  if (state === "disconnected") return "down";
  if (state === "ready") return "up";
  return "";
}