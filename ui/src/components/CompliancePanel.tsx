import { useCallback, useEffect, useState } from "react";
import { api } from "../api";
import { errorText } from "../format";
import type { ComplianceEntry, JournalArchive } from "../types";
import { Empty, ErrorBanner, Field } from "../ui";

const KIND_TEXT: Record<string, string> = {
  risk_warn: "风控告警",
  risk_reject: "报单拦截",
  cancel_rejected: "撤单拦截",
  halt_engaged: "熔断生效",
  halt_released: "熔断解除",
  order_rejected: "柜台拒单",
  conn_event: "连接事件",
  batch_cancel: "批量撤单",
  duplicate_order: "重复指令",
  config_change: "阈值变更",
  stats_snapshot: "统计快照",
};

/** 记录来源：区分本地风控、柜台回报与应用自身操作。 */
const SOURCE_TEXT: Record<string, string> = {
  local_risk: "本地风控",
  ctp: "柜台",
  app: "应用",
};

/**
 * 合规日志查询与导出：报送《程序化功能测试过程记录报告》时的取证入口。
 *
 * 数据来自 `logs/compliance/<账户>/<YYYYMMDD>.jsonl`，会话未运行也能查历史；
 * 导出写 CSV（带 BOM）到 `output/`，可直接作为报告的「拦截日志」附件。
 */
export function CompliancePanel() {
  const [index, setIndex] = useState<JournalArchive[]>([]);
  const [account, setAccount] = useState("");
  const [day, setDay] = useState("");
  const [rows, setRows] = useState<ComplianceEntry[]>([]);
  const [error, setError] = useState("");
  const [note, setNote] = useState("");
  const [busy, setBusy] = useState(false);

  const days = index.find((a) => a.name === account)?.days ?? [];

  const loadIndex = useCallback(async () => {
    const list = await api.complianceIndex();
    setIndex(list);
    // 目录被清理后原选中账户可能消失：退回第一个可用账户。
    setAccount((prev) => (list.some((a) => a.name === prev) ? prev : (list[0]?.name ?? "")));
  }, []);

  useEffect(() => {
    void loadIndex().catch((e) => setError(errorText(e)));
  }, [loadIndex]);

  // 账户或索引变化时默认选最近一个交易日（倒序第一个）。
  useEffect(() => {
    const list = index.find((a) => a.name === account)?.days ?? [];
    setDay((prev) => (list.includes(prev) ? prev : (list[0] ?? "")));
  }, [account, index]);

  useEffect(() => {
    if (!account || !day) {
      setRows([]);
      return;
    }
    let alive = true;
    api
      .complianceDay(account, day, 1000)
      .then((list) => {
        if (alive) setRows(list);
      })
      .catch((e) => {
        if (alive) setError(errorText(e));
      });
    return () => {
      alive = false;
    };
  }, [account, day]);

  const exportCsv = async () => {
    setBusy(true);
    setError("");
    setNote("");
    try {
      const path = await api.complianceExport(account, day);
      setNote(`已导出 ${rows.length} 条记录：${path}`);
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <>
      {error && <ErrorBanner message={error} onClose={() => setError("")} />}
      {note && (
        <div className="banner ok">
          <span>{note}</span>
          <button className="link" onClick={() => setNote("")}>
            关闭
          </button>
        </div>
      )}

      <div className="grid cols-3">
        <Field label="账户目录" hint="CTP 会话按账户隔离，模拟盘为 paper">
          <select
            value={account}
            onChange={(e) => setAccount(e.target.value)}
            aria-label="合规日志账户"
          >
            {index.length === 0 && <option value="">（暂无记录）</option>}
            {index.map((a) => (
              <option key={a.name} value={a.name}>
                {a.name}
              </option>
            ))}
          </select>
        </Field>
        <Field label="交易日" hint="倒序，最近一天在最上">
          <select
            value={day}
            onChange={(e) => setDay(e.target.value)}
            aria-label="合规日志交易日"
            disabled={days.length === 0}
          >
            {days.length === 0 && <option value="">（无）</option>}
            {days.map((d) => (
              <option key={d} value={d}>
                {d}
              </option>
            ))}
          </select>
        </Field>
        <Field label="导出" hint="写到 output/，可直接作为报送附件">
          <div className="row gap">
            <button
              className="primary"
              disabled={busy || !account || !day}
              onClick={() => void exportCsv()}
            >
              {busy ? "导出中…" : "导出 CSV"}
            </button>
            <button
              disabled={busy}
              onClick={() => void loadIndex().catch((e) => setError(errorText(e)))}
            >
              刷新
            </button>
          </div>
        </Field>
      </div>

      {rows.length === 0 ? (
        <Empty text={account && day ? "该交易日没有合规记录" : "选择账户与交易日后查看"} />
      ) : (
        <div className="table-wrap">
          <table>
            <thead>
              <tr>
                <th scope="col">时间</th>
                <th scope="col">类型</th>
                <th scope="col">来源</th>
                <th scope="col">合约</th>
                <th scope="col">代码</th>
                <th scope="col">说明</th>
              </tr>
            </thead>
            <tbody>
              {[...rows].reverse().map((r, i) => (
                <tr key={`${r.ts}-${r.kind}-${i}`}>
                  <td className="mono">{stamp(r.ts)}</td>
                  <td>{KIND_TEXT[r.kind] ?? r.kind}</td>
                  <td className="muted">
                    {r.source ? (SOURCE_TEXT[r.source] ?? r.source) : "-"}
                  </td>
                  <td className="mono">{r.instrument ?? "-"}</td>
                  <td className="mono muted">{r.code ?? "-"}</td>
                  <td className="muted">{r.message}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}

      <p className="muted small">
        共 {rows.length} 条（单次最多读 1000 条，完整数据看文件）。原始 JSONL：
        logs/compliance/&lt;账户&gt;/&lt;YYYYMMDD&gt;.jsonl；运行日志：logs/yixin-scope.log.*。
      </p>
    </>
  );
}

/** `NaiveDateTime` 序列化为 `YYYY-MM-DDTHH:MM:SS[.fff]`：换空格、去毫秒。 */
function stamp(ts: string): string {
  return ts.replace("T", " ").replace(/\.\d+$/, "");
}