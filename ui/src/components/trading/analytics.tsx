import { money, pct, signed } from "../../format";
import { Sparkline, Stat } from "../../ui";
import type {
  CostBreakdown,
  DiffKind,
  EquitySample,
  InstrumentSpec,
  ReconcileReport,
} from "../../types";
import { toneOf } from "./shared";

/** 实盘净值与成本归因：净值曲线 + 成本拆分 + 按品种贡献。 */
export function EquityCostPanel({
  curve,
  costs,
}: {
  curve: EquitySample[];
  costs?: CostBreakdown;
}) {
  const values = curve.map((p) => p.equity / 100);
  const first = values[0];
  const last = values[values.length - 1];
  const change = first !== undefined && last !== undefined ? last - first : 0;
  const changePct = first ? (change / Math.abs(first)) * 100 : 0;

  let peak = -Infinity;
  let maxDd = 0;
  for (const v of values) {
    peak = Math.max(peak, v);
    if (peak > 0) maxDd = Math.max(maxDd, ((peak - v) / peak) * 100);
  }

  const tone = change === 0 ? "plain" : change > 0 ? "up" : "down";
  const rows = costs?.by_product ?? [];

  return (
    <div className="cost-panel">
      <div className="cost-chart">
        <div className="cost-chart-head">
          <span className="cost-chart-title">净值曲线 · 按交易日采样</span>
          {curve.length >= 2 ? (
            <span className={`tag ${tone === "plain" ? "" : tone}`}>
              区间 {signed(change)} 元 · {signed(changePct)}%
            </span>
          ) : (
            <span className="muted small">会话运行后开始采样</span>
          )}
        </div>
        <Sparkline values={values} width={560} height={130} />
      </div>

      <div className="grid cols-4 cost-kpis">
        <Stat label="当前净值" value={last === undefined ? "-" : money(last * 100)} />
        <Stat
          label="区间收益"
          value={`${signed(change)} 元 · ${signed(changePct)}%`}
          tone={tone}
        />
        <Stat label="最大回撤" value={pct(maxDd)} tone={maxDd > 0 ? "down" : "plain"} />
        <Stat label="交易日" value={`${curve.length} 天`} />
      </div>

      <div className="table-wrap">
        <table>
          <thead>
            <tr>
              <th scope="col">成本项</th>
              <th scope="col">金额</th>
            </tr>
          </thead>
          <tbody>
            <tr>
              <td>已实现盈亏</td>
              <td className={toneOf(costs?.realized ?? null)}>{money(costs?.realized)}</td>
            </tr>
            <tr>
              <td>手续费</td>
              <td className="down">{money(costs?.commission)}</td>
            </tr>
            <tr>
              <td>滑点（统计）</td>
              <td className="muted">{money(costs?.slippage)}</td>
            </tr>
            <tr>
              <td>净贡献</td>
              <td className={toneOf(costs?.net ?? null)}>{money(costs?.net)}</td>
            </tr>
          </tbody>
        </table>
      </div>

      <div className="table-wrap">
        <table>
          <thead>
            <tr>
              <th scope="col">品种</th>
              <th scope="col">成交笔数</th>
              <th scope="col">已实现</th>
              <th scope="col">手续费</th>
              <th scope="col">净贡献</th>
            </tr>
          </thead>
          <tbody>
            {rows.length === 0 ? (
              <tr>
                <td colSpan={5} className="muted">
                  暂无成交
                </td>
              </tr>
            ) : (
              rows.map((r) => (
                <tr key={r.product}>
                  <td className="mono">{r.product}</td>
                  <td>{r.trade_count}</td>
                  <td className={toneOf(r.realized)}>{money(r.realized)}</td>
                  <td className="down">{money(r.commission)}</td>
                  <td className={toneOf(r.realized - r.commission)}>
                    {money(r.realized - r.commission)}
                  </td>
                </tr>
              ))
            )}
          </tbody>
        </table>
      </div>
    </div>
  );
}

const DIFF_TEXT: Record<DiffKind, string> = {
  local_only: "本地有 · 柜台无",
  remote_only: "柜台有 · 本地无",
  mismatch: "不一致",
};

const ORDER_STATUS_TEXT: Record<string, string> = {
  pending: "待提交",
  submitted: "已提交",
  accepted: "已接受",
  partially_filled: "部分成交",
  filled: "已成交",
  canceled: "已撤单",
  rejected: "已拒绝",
  unknown: "未知",
};

/** 本地账本与柜台账本对账面板：只读展示差异，不提供自动修复。 */
export function ReconcilePanel({
  report,
  onRun,
  busy,
  instruments = [],
}: {
  report: ReconcileReport | null;
  onRun: () => void;
  busy?: boolean;
  /** 行情数据模块的合约规格：用于在代码后展示名称。 */
  instruments?: InstrumentSpec[];
}) {
  const nameById = new Map(instruments.map((s) => [s.id, s.name]));
  const diffCount = report
    ? report.position_diffs.length + report.order_diffs.length + report.untracked_order_refs.length
    : 0;

  return (
    <div className="reconcile">
      <div className="reconcile-head">
        <div className="row gap small">
          <span className={`tag ${report ? (report.ok ? "ok" : "bad") : ""}`}>
            {report ? (report.ok ? "账本一致" : `存在 ${diffCount} 项差异`) : "尚未对账"}
          </span>
          {report && !report.ready && <span className="tag warn">柜台未就绪，仅供参考</span>}
          {report && <span className="muted small">{report.ts.replace("T", " ")}</span>}
        </div>
        <button className="ghost small-btn" onClick={onRun} disabled={busy}>
          {busy ? "对账中…" : "立即对账"}
        </button>
      </div>

      {report && (
        <>
          <div className="grid cols-3">
            <Stat label="本地权益" value={money(report.equity_local)} />
            <Stat label="柜台权益" value={money(report.equity_remote)} />
            <Stat
              label="权益差（本地-柜台）"
              value={money(report.equity_diff)}
              tone={report.equity_diff === 0 ? "plain" : report.equity_diff > 0 ? "up" : "down"}
            />
          </div>

          {report.position_diffs.length > 0 && (
            <div className="table-wrap">
              <table>
                <thead>
                  <tr>
                    <th scope="col">合约</th>
                    <th scope="col">方向</th>
                    <th scope="col">本地</th>
                    <th scope="col">柜台</th>
                    <th scope="col">差异</th>
                  </tr>
                </thead>
                <tbody>
                  {report.position_diffs.map((d) => (
                    <tr key={`${d.instrument}-${d.side}`}>
                      <td>
                        <span className="mono">{d.instrument}</span>
                        {nameById.get(d.instrument) && (
                          <span className="muted small"> · {nameById.get(d.instrument)}</span>
                        )}
                      </td>
                      <td>{d.side === "long" ? "多" : "空"}</td>
                      <td>{d.local_qty}</td>
                      <td>{d.remote_qty}</td>
                      <td className="down">{DIFF_TEXT[d.kind]}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}

          {report.order_diffs.length > 0 && (
            <div className="table-wrap">
              <table>
                <thead>
                  <tr>
                    <th scope="col">单号</th>
                    <th scope="col">柜台委托号</th>
                    <th scope="col">本地状态</th>
                    <th scope="col">柜台状态</th>
                    <th scope="col">差异</th>
                  </tr>
                </thead>
                <tbody>
                  {report.order_diffs.map((d) => (
                    <tr key={d.order_id}>
                      <td>#{d.order_id}</td>
                      <td className="mono">{d.order_ref || "-"}</td>
                      <td>{d.local_status ? ORDER_STATUS_TEXT[d.local_status] ?? d.local_status : "-"}</td>
                      <td>
                        {d.remote_status ? ORDER_STATUS_TEXT[d.remote_status] ?? d.remote_status : "-"}
                      </td>
                      <td className="down">{DIFF_TEXT[d.kind]}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}

          {report.untracked_order_refs.length > 0 && (
            <p className="small down">
              柜台存在本地无路由的委托（多为重启前下的单）：
              <span className="mono"> {report.untracked_order_refs.join("、")}</span>
            </p>
          )}

          {report.ok && <p className="small muted">资金、持仓与委托全部一致。</p>}
        </>
      )}
    </div>
  );
}
