import { useCallback, useEffect, useState } from "react";
import { api } from "../api";
import { BacktestResultView } from "../components/BacktestResultView";
import { errorText } from "../format";
import { ALL_PERIODS, useDatasets } from "../hooks/useDatasets";
import type {
  BacktestRequest,
  BacktestResult,
  InstrumentSpec,
  SessionRequest,
  StrategyInfo,
  StrategyInstanceSpec,
} from "../types";
import { Card, Empty, ErrorBanner, Field } from "../ui";
import { periodLabel } from "../watchlist";

const TEMPLATE = `// 新策略：params 可在回测/优化时被外部覆盖
// instrument 由回测/实例的「合约」注入（单合约口径），这里的值只作独立运行兜底
let params = #{ instrument: "SHFE.rb", fast: 5, slow: 20, lots: 1 };

fn on_init(ctx) {
    subscribe(ctx, params.instrument);
    log(ctx, "策略已启动");
}

fn on_bar(ctx, bar) {
    let fast = param(ctx, "fast").to_int();
    let slow = param(ctx, "slow").to_int();
    let lots = param(ctx, "lots").to_int();
    if fast <= 0 || slow <= fast {
        return;
    }
    let closes = close_series(ctx, slow + 1);
    if closes.len() < slow + 1 {
        return;
    }
    let fast_ma = ind_sma(closes, fast);
    let slow_ma = ind_sma(closes, slow);
    if fast_ma != fast_ma || slow_ma != slow_ma {
        return; // NaN：数据不足
    }
    let pos = position(ctx, params.instrument);
    if fast_ma > slow_ma && pos.long == 0 {
        buy(ctx, params.instrument, lots);
    } else if fast_ma < slow_ma && pos.long > 0 {
        sell_close(ctx, params.instrument, pos.long);
    }
}
`;

export default function StrategyPage({ instruments }: { instruments: InstrumentSpec[] }) {
  const [list, setList] = useState<StrategyInfo[]>([]);
  const [name, setName] = useState("");
  const [source, setSource] = useState("");
  /** 磁盘上的版本：与编辑器内容不一致即「未保存」，一键运行会明确标注。 */
  const [savedSource, setSavedSource] = useState("");
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState("");
  const [error, setError] = useState("");
  // 一键运行设置：只回测/回放主合约，参数走脚本默认值（要调参用「回测」页）。
  const [market, setMarket] = useState({
    instrument: "",
    period: "1d",
    from: "",
    to: "",
  });
  const [running, setRunning] = useState<"" | "backtest" | "paper">("");
  const [result, setResult] = useState<BacktestResult | null>(null);
  const [runNote, setRunNote] = useState("");
  const dirty = source !== savedSource;

  // 历史数据入口统一走数据模块：只允许选有数据的合约与对应周期。
  const { instruments: dataInstruments } = useDatasets(instruments);
  const dataEntry = dataInstruments.find((d) => d.id === market.instrument);
  const periodOptions = dataEntry && dataEntry.periods.length > 0 ? dataEntry.periods : ALL_PERIODS;

  // 数据就绪后对齐当前选择：没有数据就切到第一个有数据的合约。
  useEffect(() => {
    if (dataInstruments.length === 0) return;
    const current = dataInstruments.find((d) => d.id === market.instrument);
    if (current) {
      if (!current.periods.includes(market.period)) {
        setMarket((m) => ({ ...m, period: current.periods[0] ?? m.period }));
      }
      return;
    }
    const first = dataInstruments[0];
    setMarket((m) => ({
      ...m,
      instrument: first.id,
      period: first.periods.includes(m.period) ? m.period : (first.periods[0] ?? "1d"),
    }));
  }, [dataInstruments, market.instrument, market.period]);

  /** 切合约时周期自动落到该合约有数据的周期。 */
  const pickInstrument = (id: string) => {
    const entry = dataInstruments.find((d) => d.id === id);
    const period =
      entry && entry.periods.includes(market.period) ? market.period : (entry?.periods[0] ?? market.period);
    setMarket((m) => ({ ...m, instrument: id, period }));
  };

  const refresh = useCallback(async () => {
    try {
      const items = await api.listStrategies();
      setList(items);
      if (!name && items.length > 0) {
        setName(items[0].name);
        const text = await api.readStrategy(items[0].name);
        setSource(text);
        setSavedSource(text);
      }
    } catch (e) {
      setError(errorText(e));
    }
  }, [name]);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  const open = async (target: string) => {
    setError("");
    setMessage("");
    setResult(null);
    setRunNote("");
    try {
      setName(target);
      const text = await api.readStrategy(target);
      setSource(text);
      setSavedSource(text);
    } catch (e) {
      setError(errorText(e));
    }
  };

  const save = async () => {
    setBusy(true);
    setError("");
    setMessage("");
    try {
      await api.saveStrategy(name.trim(), source);
      setSavedSource(source);
      setMessage(`已保存 ${name.trim()}.rhai（编译通过）`);
      await refresh();
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };

  /** 一键运行共用：主合约/周期/区间取自运行设置，参数不覆盖（用脚本默认）。 */
  const marketFields = () => ({
    instrument: market.instrument.trim(),
    period: market.period,
    from: market.from || null,
    to: market.to || null,
  });

  const runBacktest = async () => {
    setRunning("backtest");
    setError("");
    setMessage("");
    setRunNote("");
    try {
      const req: BacktestRequest = {
        ...marketFields(),
        instruments: [],
        strategy: { kind: "script", name: name.trim() || "未命名" },
        initial_balance: null,
        slippage_ticks: null,
        max_fill_participation: null,
        leg_delay_bars: null,
        leg_delay_slip_ticks: null,
        margin_discount: null,
        params: {},
        monte_carlo: true,
      };
      const r = await api.runBacktestSource(req, source);
      setResult(r);
      setRunNote(
        dirty
          ? "已用编辑器当前内容回测（未保存版本，未写入 strategies/）"
          : "已用已保存版本回测",
      );
    } catch (e) {
      setError(errorText(e));
    } finally {
      setRunning("");
    }
  };

  const runPaper = async () => {
    setRunning("paper");
    setError("");
    setMessage("");
    setRunNote("");
    try {
      const req: SessionRequest = {
        ...marketFields(),
        instruments: [],
        initial_balance: null,
        slippage_ticks: null,
      };
      await api.startPaper(req);
      const spec: StrategyInstanceSpec = {
        name: `${name.trim() || "未命名"}（未保存）`,
        strategy: { kind: "script", name: name.trim() || "未命名" },
        instruments: [market.instrument.trim()],
        params: {},
        enabled: true,
        group: null,
      };
      await api.addInstanceSource(spec, source);
      setMessage("已启动模拟盘回放并加入「未保存」实例，切到「交易台」查看");
    } catch (e) {
      setError(errorText(e));
    } finally {
      setRunning("");
    }
  };

  return (
    <>
      <div className="page-head">
        <div>
          <h1>策略库</h1>
          <p>Rhai 脚本：保存前先编译，语法错误不会写进磁盘。</p>
        </div>
        <div className="row gap">
          <button
            className="ghost"
            onClick={() => {
              setName("");
              setSource(TEMPLATE);
              setSavedSource("");
              setResult(null);
              setRunNote("");
              setMessage("");
              setError("");
            }}
          >
            新建
          </button>
          <button className="ghost" onClick={() => void runBacktest()} disabled={running !== ""}>
            {running === "backtest" ? "回测中…" : "一键回测"}
          </button>
          <button className="ghost" onClick={() => void runPaper()} disabled={running !== ""}>
            {running === "paper" ? "启动中…" : "一键回放"}
          </button>
          <button className="primary" onClick={() => void save()} disabled={busy || !name.trim()}>
            {busy ? "保存中…" : "保存"}
          </button>
        </div>
      </div>

      {error && <ErrorBanner message={error} onClose={() => setError("")} />}
      {message && (
        <div className="banner ok">
          <span>{message}</span>
          <button className="link" onClick={() => setMessage("")}>
            关闭
          </button>
        </div>
      )}

      <div className="split">
        <Card title="脚本列表">
          {list.length === 0 ? (
            <Empty text="strategies/ 下还没有 .rhai 文件" />
          ) : (
            <div className="nav">
              {list.map((s) => (
                <button
                  key={s.name}
                  className={s.name === name ? "active" : ""}
                  onClick={() => void open(s.name)}
                >
                  <span className="mono">{s.name}</span>
                  <span className="muted small">{s.bytes} B</span>
                </button>
              ))}
            </div>
          )}
        </Card>

        <Card
          title={name ? `${name}.rhai` : "未命名脚本"}
          subtitle="可用函数：on_bar/on_tick/buy/sell/bars/series/ind_sma/ind_atr/position/account…"
        >
          <div className="grid">
            <Field label="文件名" hint="不带 .rhai">
              <input value={name} onChange={(e) => setName(e.target.value)} placeholder="my_strategy" />
            </Field>
            <textarea value={source} onChange={(e) => setSource(e.target.value)} spellCheck={false} />
          </div>
        </Card>
      </div>

      <Card
        title="一键运行"
        subtitle="用编辑器当前内容回测 / 回放：源码不落盘，参数走脚本默认值，合约取下方所选"
      >
        <div className="grid cols-4">
          <Field
            label="合约"
            hint={
              dataInstruments.length === 0
                ? "数据页暂无可用数据集"
                : "回测 / 回放主合约（仅列出有数据的）"
            }
          >
            <select value={market.instrument} onChange={(e) => pickInstrument(e.target.value)}>
              {!dataEntry && market.instrument && (
                <option value={market.instrument}>{`${market.instrument}（无数据）`}</option>
              )}
              {dataInstruments.map((d) => (
                <option key={d.id} value={d.id}>
                  {`${d.id} · ${d.name}`}
                </option>
              ))}
            </select>
          </Field>
          <Field label="周期" hint="仅显示该合约有数据（或可合成）的周期">
            <select
              value={market.period}
              onChange={(e) => setMarket({ ...market, period: e.target.value })}
            >
              {periodOptions.map((p) => (
                <option key={p} value={p}>
                  {periodLabel(p)}
                </option>
              ))}
              {market.period && !periodOptions.includes(market.period) && (
                <option value={market.period}>{periodLabel(market.period)}</option>
              )}
            </select>
          </Field>
          <Field label="起始日期" hint="留空从头">
            <input
              type="date"
              value={market.from}
              onChange={(e) => setMarket({ ...market, from: e.target.value })}
            />
          </Field>
          <Field label="结束日期" hint="留空到最新">
            <input
              type="date"
              value={market.to}
              onChange={(e) => setMarket({ ...market, to: e.target.value })}
            />
          </Field>
        </div>
        {dirty && (
          <p className="small muted">
            有未保存修改：一键回测 / 回放跑的是编辑器当前内容，不会写入 strategies/。
          </p>
        )}
        {runNote && <p className="small muted">{runNote}</p>}
      </Card>

      {result && <BacktestResultView result={result} instruments={instruments} />}
    </>
  );
}
