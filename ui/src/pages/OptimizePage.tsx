import { useEffect, useState } from "react";
import { api } from "../api";
import {
  BacktestForm,
  defaultForm,
  toRequest,
  type BacktestFormState,
} from "../BacktestForm";
import { errorText, num, pct, yuan } from "../format";
import type { BacktestResult, InstrumentSpec, OptimizeResponse, StrategyInfo } from "../types";
import { Card, Empty, ErrorBanner, Field, Sparkline } from "../ui";

/** 容量测试的参与率扫描点（占该 bar 成交量比例）。 */
const CAPACITY_POINTS = [0.01, 0.02, 0.05, 0.1, 0.2];

/** 一个扫描轴：参数名 + 起始/结束/步进。 */
interface AxisRow {
  name: string;
  start: string;
  end: string;
  step: string;
}

/** 单轴候选值上限，避免误填大步长区间把界面算死。 */
const MAX_AXIS_VALUES = 1000;

/** 按起始/结束/步进展开候选值；结束留空则只扫起始值。 */
function axisValues(row: AxisRow): number[] {
  const start = Number(row.start);
  if (row.start.trim() === "" || !Number.isFinite(start)) return [];
  const end = row.end.trim() === "" ? start : Number(row.end);
  const step = Number(row.step);
  if (!Number.isFinite(end) || !Number.isFinite(step) || step === 0) return [start];
  const dir = end >= start ? 1 : -1;
  const size = Math.abs(step);
  const out: number[] = [];
  for (let i = 0; i < MAX_AXIS_VALUES; i += 1) {
    const v = Number((start + i * size * dir).toFixed(10));
    if (dir > 0 ? v > end : v < end) break;
    out.push(v);
  }
  return out.length > 0 ? out : [start];
}

/** 只保留有参数名且有候选值的轴。 */
function buildAxes(rows: AxisRow[]): [string, number[]][] {
  const axes: [string, number[]][] = [];
  for (const row of rows) {
    const name = row.name.trim();
    if (!name) continue;
    const values = axisValues(row);
    if (values.length > 0) axes.push([name, values]);
  }
  return axes;
}

/** 切换内置策略时的默认扫描轴。 */
function defaultAxes(kind: BacktestFormState["kind"]): AxisRow[] {
  if (kind === "breakout") {
    return [
      { name: "entry", start: "10", end: "30", step: "10" },
      { name: "exit", start: "5", end: "20", step: "5" },
    ];
  }
  if (kind === "sma") {
    return [
      { name: "fast", start: "3", end: "13", step: "5" },
      { name: "slow", start: "20", end: "60", step: "20" },
    ];
  }
  return [];
}

export default function OptimizePage({
  instruments,
  strategies,
}: {
  instruments: InstrumentSpec[];
  strategies: StrategyInfo[];
}) {
  // 合约与周期由「数据」页的数据集决定，表单只留空位，数据就绪后自动选中第一份。
  const [form, setForm] = useState<BacktestFormState>(() => defaultForm("", "", strategies));
  const [axisRows, setAxisRows] = useState<AxisRow[]>(() => defaultAxes("sma"));
  const [splitText, setSplitText] = useState("");
  const [mode, setMode] = useState<"grid" | "random" | "ga">("grid");
  const [result, setResult] = useState<OptimizeResponse | null>(null);
  const [busy, setBusy] = useState(false);
  const [elapsed, setElapsed] = useState(0);
  const [error, setError] = useState("");
  // 容量测试：固定策略参数，扫描单 bar 成交量参与率。
  const [capacity, setCapacity] = useState<{ participation: number; result: BacktestResult }[]>(
    [],
  );
  const [capBusy, setCapBusy] = useState(false);

  // 扫描在后台线程执行，界面保持可交互；这里只计时，给用户一个"还活着"的信号。
  useEffect(() => {
    if (!busy) return;
    setElapsed(0);
    const timer = window.setInterval(() => setElapsed((v) => v + 1), 1000);
    return () => window.clearInterval(timer);
  }, [busy]);

  // 切换内置策略时给出匹配的默认扫描轴，避免扫了不生效的参数。
  useEffect(() => {
    setAxisRows(defaultAxes(form.kind));
  }, [form.kind]);

  const axes = buildAxes(axisRows);
  const combos = axes.reduce((acc, [, vs]) => acc * vs.length, 1);
  const split = splitText.trim() === "" ? null : Number(splitText);
  const hasOos = !!result?.results[0]?.oos_metrics;

  const patchAxis = (i: number, key: keyof AxisRow, v: string) =>
    setAxisRows((rows) => rows.map((row, idx) => (idx === i ? { ...row, [key]: v } : row)));
  const addAxis = () =>
    setAxisRows((rows) => [...rows, { name: "", start: "", end: "", step: "1" }]);
  const removeAxis = (i: number) => setAxisRows((rows) => rows.filter((_, idx) => idx !== i));

  const run = async () => {
    setBusy(true);
    setError("");
    try {
      setResult(
        await api.runOptimize({
          base: toRequest(form),
          grid: { axes },
          split,
          mode,
          ...(mode === "ga"
            ? { population_size: 32, generations: 10, crossover_rate: 0.8, mutation_rate: 0.1 }
            : {}),
        }),
      );
    } catch (e) {
      setError(errorText(e));
      setResult(null);
    } finally {
      setBusy(false);
    }
  };

  const keys = result?.results[0] ? Object.keys(result.results[0].params) : [];

  const runCapacity = async () => {
    setCapBusy(true);
    setError("");
    setCapacity([]);
    try {
      const base = toRequest(form);
      const out: { participation: number; result: BacktestResult }[] = [];
      for (const participation of CAPACITY_POINTS) {
        const r = await api.runBacktest({ ...base, max_fill_participation: participation });
        out.push({ participation, result: r });
      }
      setCapacity(out);
    } catch (e) {
      setError(errorText(e));
    } finally {
      setCapBusy(false);
    }
  };

  return (
    <>
      <div className="page-head">
        <div>
          <h1>参数优化</h1>
          <p>
            网格并行扫描（rayon），按 卡玛 → 夏普 → 年化 排序；填写样本内比例可启用
            walk-forward 并用样本外表现排序。
          </p>
        </div>
        <button
          className="primary"
          onClick={() => void run()}
          disabled={busy || axes.length === 0}
        >
          {busy ? `扫描中… ${elapsed}s` : `扫描 ${combos} 组`}
        </button>
      </div>

      {error && <ErrorBanner message={error} onClose={() => setError("")} />}

      <div className="split">
        <Card title="参数">
          <BacktestForm
            value={form}
            onChange={setForm}
            instruments={instruments}
            strategies={strategies}
          />
          <div className="hr" />
          <div className="grid">
            <div className="field">
              <span className="field-label" title="每个参数一行，按起始 → 结束、步进展开候选值">
                扫描轴 <em className="muted">参数名 / 起始 / 结束 / 步进</em>
              </span>
              {axisRows.map((row, i) => {
                const values = axisValues(row);
                return (
                  <div key={i}>
                    <div className="row gap">
                      <input
                        style={{ flex: "1.3 1 0", minWidth: 0 }}
                        placeholder="参数名"
                        value={row.name}
                        onChange={(e) => patchAxis(i, "name", e.target.value)}
                      />
                      <input
                        style={{ flex: "1 1 0", minWidth: 0 }}
                        placeholder="起始"
                        value={row.start}
                        onChange={(e) => patchAxis(i, "start", e.target.value)}
                      />
                      <input
                        style={{ flex: "1 1 0", minWidth: 0 }}
                        placeholder="结束"
                        value={row.end}
                        onChange={(e) => patchAxis(i, "end", e.target.value)}
                      />
                      <input
                        style={{ flex: "1 1 0", minWidth: 0 }}
                        placeholder="步进"
                        value={row.step}
                        onChange={(e) => patchAxis(i, "step", e.target.value)}
                      />
                      <button className="ghost" title="删除该参数轴" onClick={() => removeAxis(i)}>
                        ×
                      </button>
                    </div>
                    {row.name.trim() !== "" && (
                      <p className="muted small" style={{ margin: "0.2rem 0 0" }}>
                        {row.name.trim()} = {values.length > 0 ? values.join(", ") : "—"}
                      </p>
                    )}
                  </div>
                );
              })}
              <button className="ghost" style={{ alignSelf: "flex-start" }} onClick={addAxis}>
                + 添加参数轴
              </button>
            </div>
            <div className="grid cols-2">
              <Field label="样本内比例" hint="0.05~0.95，空则全样本">
                <input
                  value={splitText}
                  placeholder="0.7"
                  onChange={(e) => setSplitText(e.target.value)}
                />
              </Field>
              <Field label="优化方式" hint="网格全扫 / 随机搜索 / 遗传算法">
                <select value={mode} onChange={(e) => setMode(e.target.value as typeof mode)}>
                  <option value="grid">网格搜索</option>
                  <option value="random">随机搜索</option>
                  <option value="ga">遗传算法</option>
                </select>
              </Field>
            </div>
            <p className="muted small">
              共 {axes.length} 个轴 / {combos} 组组合
              {split !== null && Number.isFinite(split) ? ` · walk-forward ${split}` : ""}
            </p>
          </div>
        </Card>

        <Card
          title="扫描结果"
          subtitle={
            result ? `${result.combos} 组，耗时 ${result.elapsed_ms} ms` : "按综合评分降序"
          }
        >
          {!result ? (
            <Empty text="配置扫描轴后开始优化" />
          ) : result.results.length === 0 ? (
            <Empty text="全部组合都失败了，请检查数据与参数" />
          ) : (
            <div className="scroll" style={{ maxHeight: "25.6rem" }}>
              <table>
                <thead>
                  <tr>
                    <th scope="col">#</th>
                    {keys.map((k) => (
                      <th scope="col" key={k}>{k}</th>
                    ))}
                    <th scope="col">样本内收益</th>
                    <th scope="col">回撤</th>
                    <th scope="col">夏普</th>
                    <th scope="col">卡玛</th>
                    {hasOos && <th scope="col">样本外收益</th>}
                    {hasOos && <th scope="col">样本外回撤</th>}
                    {hasOos && <th scope="col">样本外卡玛</th>}
                    <th scope="col">期末权益</th>
                    <th scope="col">笔数</th>
                  </tr>
                </thead>
                <tbody>
                  {result.results.slice(0, 60).map((r, i) => (
                    <tr key={i}>
                      <td>{i + 1}</td>
                      {keys.map((k) => (
                        <td key={k} className="mono">
                          {num(r.params[k], 0)}
                        </td>
                      ))}
                      <td className={r.metrics.total_return_pct >= 0 ? "up" : "down"}>
                        {pct(r.metrics.total_return_pct)}
                      </td>
                      <td className="down">{pct(r.metrics.max_drawdown_pct)}</td>
                      <td>{num(r.metrics.sharpe)}</td>
                      <td>{num(r.metrics.calmar)}</td>
                      {hasOos && (
                        <td
                          className={
                            (r.oos_metrics?.total_return_pct ?? 0) >= 0 ? "up" : "down"
                          }
                        >
                          {pct(r.oos_metrics?.total_return_pct ?? null)}
                        </td>
                      )}
                      {hasOos && (
                        <td className="down">{pct(r.oos_metrics?.max_drawdown_pct ?? null)}</td>
                      )}
                      {hasOos && <td>{num(r.oos_metrics?.calmar ?? null)}</td>}
                      <td>{yuan(r.metrics.final_equity)}</td>
                      <td>{r.metrics.trade_count}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}
        </Card>
      </div>

      <Card
        title="容量测试"
        subtitle="固定策略参数，扫描单根 bar 的最大成交参与率；参与率越低越接近真实容量约束"
        actions={
          <button className="ghost" disabled={capBusy || busy} onClick={() => void runCapacity()}>
            {capBusy ? "测试中…" : "开始容量测试"}
          </button>
        }
      >
        {capacity.length === 0 ? (
          <Empty text="点击「开始容量测试」按参与率 1% / 2% / 5% / 10% / 20% 各跑一次回测" />
        ) : (
          <>
            <Sparkline values={capacity.map((c) => c.result.metrics.total_return_pct)} />
            <div className="scroll" style={{ maxHeight: "25.6rem" }}>
              <table>
                <thead>
                  <tr>
                    <th scope="col">参与率</th>
                    <th scope="col">总收益</th>
                    <th scope="col">最大回撤</th>
                    <th scope="col">夏普</th>
                    <th scope="col">期末权益</th>
                    <th scope="col">成交笔数</th>
                  </tr>
                </thead>
                <tbody>
                  {capacity.map(({ participation, result: r }) => (
                    <tr key={participation}>
                      <td className="mono">{Math.round(participation * 100)}%</td>
                      <td className={r.metrics.total_return_pct >= 0 ? "up" : "down"}>
                        {pct(r.metrics.total_return_pct)}
                      </td>
                      <td className="down">{pct(r.metrics.max_drawdown_pct)}</td>
                      <td>{num(r.metrics.sharpe)}</td>
                      <td>{yuan(r.metrics.final_equity)}</td>
                      <td>{r.metrics.trade_count}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
            <p className="muted small">
              曲线随参与率提高应单调上升；若某点成交量数据缺失（成交笔数明显偏少），结果会失真，请先补齐数据。
            </p>
          </>
        )}
      </Card>
    </>
  );
}
