import type {
  BacktestRequest,
  DatasetReadiness,
  InstrumentSpec,
  ScriptParamSpec,
  SessionRequest,
  StrategyInfo,
} from "./types";
import { useEffect, useId, useState } from "react";

import { api } from "./api";
import { errorText } from "./format";
import { Field } from "./ui";
import { useDataRevision } from "./hooks/useDataRevision";
import { ALL_PERIODS, useDatasets } from "./hooks/useDatasets";
import { periodLabel } from "./watchlist";

export interface BacktestFormState {
  instrument: string;
  period: string;
  kind: "sma" | "breakout" | "script";
  fast: number;
  slow: number;
  entry: number;
  exit: number;
  lots: number;
  script: string;
  /** 脚本已注册参数的逐项覆盖值（未填 = 用脚本默认）；仅 kind=script 时使用。 */
  params: Record<string, string>;
  /** 脚本参数的声明类型：`number` / `text`，决定覆盖值按数字还是文本透传。 */
  paramKinds: Record<string, string>;
  from: string;
  to: string;
  initialBalance: string;
  slippage: string;
  paramsText: string;
}

export function defaultForm(
  instrument: string,
  period: string,
  strategies: StrategyInfo[],
): BacktestFormState {
  return {
    instrument,
    period,
    kind: "sma",
    fast: 5,
    slow: 20,
    entry: 20,
    exit: 10,
    lots: 1,
    script: strategies[0]?.name ?? "",
    params: {},
    paramKinds: {},
    from: "",
    to: "",
    initialBalance: "",
    slippage: "",
    paramsText: "",
  };
}

/** 把表单里的 `fast=5, symbol=rb` 解析成参数覆盖：数字转 number，其余按文本。 */
export function parseParams(text: string): Record<string, number | string> {
  const out: Record<string, number | string> = {};
  for (const piece of text.split(/[,\n]/)) {
    const [k, v] = piece.split(/[=:]/).map((s) => s.trim());
    if (!k || !v) continue;
    const n = Number(v);
    out[k] = Number.isFinite(n) ? n : v;
  }
  return out;
}

/** 把逐参数输入框的值解析成覆盖：留空跳过，回落脚本默认。
 *
 * 文本参数（声明为 `text`）原样透传，避免 `"123"` 这类数字样子的合约被转成数字。
 */
export function parseParamsRecord(
  record: Record<string, string>,
  kinds: Record<string, string> = {},
): Record<string, number | string> {
  const out: Record<string, number | string> = {};
  for (const [k, v] of Object.entries(record)) {
    if (!k || v.trim() === "") continue;
    const text = v.trim();
    if (kinds[k] === "text") {
      out[k] = text;
      continue;
    }
    const n = Number(text);
    out[k] = Number.isFinite(n) ? n : text;
  }
  return out;
}

export function toRequest(form: BacktestFormState): BacktestRequest {
  return {
    instrument: form.instrument,
    instruments: [],
    period: form.period || "1d",
    strategy:
      form.kind === "sma"
        ? { kind: "sma_cross", fast: form.fast, slow: form.slow, lots: form.lots }
        : form.kind === "breakout"
          ? { kind: "breakout", entry: form.entry, exit: form.exit, lots: form.lots }
          : { kind: "script", name: form.script },
    from: form.from || null,
    to: form.to || null,
    initial_balance: form.initialBalance ? Number(form.initialBalance) : null,
    slippage_ticks: form.slippage ? Number(form.slippage) : null,
    max_fill_participation: null,
    leg_delay_bars: null,
    leg_delay_slip_ticks: null,
    margin_discount: null,
    // 逐参数输入框优先于遗留的自由文本覆盖；留空项不覆盖、回落脚本默认值。
    params: {
      ...parseParams(form.paramsText),
      ...parseParamsRecord(form.params, form.paramKinds),
    },
    // 回测默认附带蒙特卡洛鲁棒性检验：样本量远小于 1000 次重采样成本可忽略。
    monte_carlo: true,
  };
}

/** 会话启动请求：只含通道/回放与订阅，策略由「策略实例」单独配置。
 *
 * `watchlist` 由调用方从自选列表自动带入；已保存实例的合约由后端再行并入。
 */
export function toSessionRequest(form: BacktestFormState, watchlist: string[] = []): SessionRequest {
  return {
    instrument: form.instrument.trim(),
    instruments: watchlist.map((s) => s.trim()).filter(Boolean),
    period: form.period || "1d",
    from: form.from || null,
    to: form.to || null,
    initial_balance: form.initialBalance ? Number(form.initialBalance) : null,
    slippage_ticks: form.slippage ? Number(form.slippage) : null,
  };
}

export function BacktestForm({
  value,
  onChange,
  instruments,
  strategies,
  mode = "backtest",
  channel = "paper",
}: {
  value: BacktestFormState;
  onChange: (next: BacktestFormState) => void;
  instruments: InstrumentSpec[];
  strategies: StrategyInfo[];
  /** `session` = 通道与订阅：隐藏策略字段，只留通道/回放与订阅。 */
  mode?: "backtest" | "session";
  /** 会话通道：实盘下周期/起止/滑点与数据预检都不生效，需要隐藏。 */
  channel?: "paper" | "ctp";
}) {
  const set = <K extends keyof BacktestFormState>(key: K, v: BacktestFormState[K]) =>
    onChange({ ...value, [key]: v });
  const instrumentListId = useId();
  const session = mode === "session";
  const ctp = session && channel === "ctp";

  // 历史数据入口统一走数据模块的数据集：只列确实有数据、可回测的合约与周期。
  const { instruments: dataInstruments, loading: dataLoading } = useDatasets(instruments);
  const dataEntry = dataInstruments.find((d) => d.id === value.instrument);
  const periodOptions = dataEntry && dataEntry.periods.length > 0 ? dataEntry.periods : ALL_PERIODS;

  // 回测/优化页对齐到可用数据集：当前合约有数据但周期不可回测时换周期，
  // 完全没有数据时切到第一个有数据的合约，避免空跑报错。
  // 会话模式的主合约跟随图表选择，只做周期兜底，不强制换合约。
  useEffect(() => {
    if (ctp || dataInstruments.length === 0) return;
    const entry = dataInstruments.find((d) => d.id === value.instrument);
    if (entry) {
      if (!session && entry.periods.length > 0 && !entry.periods.includes(value.period)) {
        onChange({ ...value, period: entry.periods[0] });
      }
      return;
    }
    if (session) return;
    const first = dataInstruments[0];
    const period = first.periods.includes(value.period) ? value.period : (first.periods[0] ?? "1d");
    onChange({ ...value, instrument: first.id, period });
  }, [session, ctp, dataInstruments, value, onChange]);

  // 数据就绪度预检：与回测/模拟盘的后端门禁同一口径，提前暴露缺数据与未更新。
  const dataRevision = useDataRevision();
  const [readiness, setReadiness] = useState<DatasetReadiness[]>([]);
  const [readinessErr, setReadinessErr] = useState("");

  // 脚本参数声明：选中脚本后拉取顶层 params 的名称/类型/默认值，按类型渲染控件。
  // 拉取失败不阻塞回测（回落到自由文本覆盖）。
  const [scriptSchema, setScriptSchema] = useState<ScriptParamSpec[]>([]);
  const [scriptParamsErr, setScriptParamsErr] = useState("");

  useEffect(() => {
    if (session || value.kind !== "script" || !value.script) {
      setScriptSchema([]);
      setScriptParamsErr("");
      return;
    }
    let alive = true;
    api
      .strategyParamSchema(value.script)
      .then((specs) => {
        if (!alive) return;
        // 合约由上面的「合约」决定，后端会强制注入，不再作为脚本参数让用户重复填写。
        const visible = specs.filter((spec) => spec.name !== "instrument");
        setScriptSchema(visible);
        setScriptParamsErr("");
        // 换脚本时整组重建：避免上一个脚本的覆盖值残留成新脚本的「幽灵参数」。
        const params: Record<string, string> = {};
        const kinds: Record<string, string> = {};
        for (const spec of visible) {
          kinds[spec.name] = spec.kind;
          const def = spec.kind === "text" ? spec.default_text : spec.default_number;
          if (def !== null && def !== undefined) params[spec.name] = String(def);
        }
        onChange({ ...value, params, paramKinds: kinds });
      })
      .catch((e) => {
        if (!alive) return;
        setScriptSchema([]);
        setScriptParamsErr(errorText(e));
      });
    return () => {
      alive = false;
    };
  }, [value.kind, value.script, session, onChange]);

  useEffect(() => {
    // 实盘按 tick 驱动、不读历史 K 线，就绪度预检在 CTP 下没有意义，也只会报误导性缺口。
    if (ctp) {
      setReadiness([]);
      setReadinessErr("");
      return;
    }
    const period = value.period.trim();
    const primary = value.instrument.trim();
    if (!period || !primary) {
      setReadiness([]);
      setReadinessErr("");
      return;
    }
    // 会话模式只预检主合约（自选/实例合约由后端在回放时容错跳过）。
    const legs = [primary];
    const targets = [...new Set(legs.filter((leg) => leg.length > 0))];
    let alive = true;
    // 输入过程中做防抖，避免每个按键都扫一遍数据目录。
    const timer = window.setTimeout(() => {
      void Promise.all(
        targets.map((leg) =>
          api.datasetReadiness(leg, period, value.from || null, value.to || null),
        ),
      )
        .then((list) => {
          if (!alive) return;
          setReadiness(list);
          setReadinessErr(list.flatMap((r) => (r.level === "error" ? r.messages : [])).join("；"));
        })
        .catch((e) => {
          if (!alive) return;
          setReadiness([]);
          setReadinessErr(errorText(e));
        });
    }, 350);
    return () => {
      alive = false;
      window.clearTimeout(timer);
    };
  }, [
    value.instrument,
    value.period,
    value.from,
    value.to,
    session,
    ctp,
    dataRevision,
  ]);

  /** 选中合约后周期自动落到该合约有数据的周期，避免出现无数据组合。 */
  const pickInstrument = (id: string) => {
    const entry = dataInstruments.find((d) => d.id === id);
    const period =
      entry && entry.periods.includes(value.period) ? value.period : (entry?.periods[0] ?? value.period);
    onChange({ ...value, instrument: id, period });
  };

  // CTP 的主合约是订阅与断流监测标的，允许手填。
  const ctpInstrumentField = (
    <Field label="主合约">
      {/* 期权合约数量大且按需导入，这里用可输入的下拉建议而非定长列表。 */}
      <input
        list={instrumentListId}
        value={value.instrument}
        placeholder="如 SHFE.rb2601、SHFE.rb2612C2750、DCE.m2612-C-3000"
        onChange={(e) => set("instrument", e.target.value)}
      />
      <datalist id={instrumentListId}>
        {instruments.map((s) => (
          <option key={s.id} value={s.id}>
            {s.name}
          </option>
        ))}
      </datalist>
    </Field>
  );

  // 回测/优化与会话统一：合约只从已落盘数据里选，周期再单独选。
  // 单合约口径下合约由这里决定，脚本参数里不再重复填写 instrument。
  const instrumentField = (
    <Field
      label="合约"
      hint={
        dataLoading
          ? "读取数据集…"
          : dataInstruments.length === 0
            ? "数据页暂无可用数据集"
            : "仅列出已落盘数据的合约"
      }
    >
      <select value={value.instrument} onChange={(e) => pickInstrument(e.target.value)}>
        {!dataEntry && value.instrument && (
          <option value={value.instrument}>{`${value.instrument}（无数据）`}</option>
        )}
        {dataInstruments.map((d) => (
          <option key={d.id} value={d.id}>
            {`${d.id} · ${d.name}`}
          </option>
        ))}
      </select>
      {!dataLoading && dataInstruments.length === 0 && (
        <p className="muted small">请先在「数据」页导入或生成数据</p>
      )}
    </Field>
  );

  return (
    <div className="grid">
      {ctp ? (
        ctpInstrumentField
      ) : (
        <div className="grid cols-2">
          {instrumentField}
          <Field label="周期" hint="仅显示该合约有数据（或可合成）的周期">
            <select value={value.period} onChange={(e) => set("period", e.target.value)}>
              {periodOptions.map((p) => (
                <option key={p} value={p}>
                  {periodLabel(p)}
                </option>
              ))}
              {/* 历史配置或会话跟随的周期可能不在可选范围，补一个选项避免下拉框显示为空。 */}
              {value.period && !periodOptions.includes(value.period) && (
                <option value={value.period}>{periodLabel(value.period)}</option>
              )}
            </select>
          </Field>
        </div>
      )}

      {!session && (
        <>
          <div className="grid cols-2">
            <Field label="策略类型">
              <select
                value={value.kind}
                onChange={(e) => set("kind", e.target.value as BacktestFormState["kind"])}
              >
                <option value="sma">内置双均线</option>
                <option value="breakout">内置通道突破</option>
                <option value="script">Rhai 脚本</option>
              </select>
            </Field>
            {value.kind !== "script" ? (
              <Field label="手数">
                <input
                  type="number"
                  min={1}
                  value={value.lots}
                  onChange={(e) => set("lots", Number(e.target.value))}
                />
              </Field>
            ) : (
              <Field label="脚本">
                <select value={value.script} onChange={(e) => set("script", e.target.value)}>
                  {strategies.map((s) => (
                    <option key={s.name} value={s.name}>
                      {s.name}
                    </option>
                  ))}
                </select>
              </Field>
            )}
          </div>

          {value.kind === "sma" ? (
            <div className="grid cols-2">
              <Field label="快线">
                <input
                  type="number"
                  min={1}
                  value={value.fast}
                  onChange={(e) => set("fast", Number(e.target.value))}
                />
              </Field>
              <Field label="慢线">
                <input
                  type="number"
                  min={1}
                  value={value.slow}
                  onChange={(e) => set("slow", Number(e.target.value))}
                />
              </Field>
            </div>
          ) : value.kind === "breakout" ? (
            <div className="grid cols-2">
              <Field label="入场通道" hint="突破 N 根高点">
                <input
                  type="number"
                  min={1}
                  value={value.entry}
                  onChange={(e) => set("entry", Number(e.target.value))}
                />
              </Field>
              <Field label="离场通道" hint="跌破 M 根低点">
                <input
                  type="number"
                  min={1}
                  value={value.exit}
                  onChange={(e) => set("exit", Number(e.target.value))}
                />
              </Field>
            </div>
          ) : scriptSchema.length > 0 ? (
            <>
              <div className="grid cols-2">
                {scriptSchema.map((spec) => (
                  <Field
                    key={spec.name}
                    label={spec.name}
                    hint={spec.kind === "text" ? "文本参数" : "留空用脚本默认"}
                  >
                    <input
                      type={spec.kind === "text" ? "text" : "number"}
                      value={value.params[spec.name] ?? ""}
                      placeholder={
                        spec.kind === "text"
                          ? (spec.default_text ?? "")
                          : spec.default_number === null
                            ? ""
                            : String(spec.default_number)
                      }
                      onChange={(e) =>
                        set("params", { ...value.params, [spec.name]: e.target.value })
                      }
                    />
                  </Field>
                ))}
              </div>
              {scriptParamsErr && (
                <p className="small down">参数声明解析失败：{scriptParamsErr}</p>
              )}
            </>
          ) : (
            <Field label="参数覆盖" hint="如 fast=10, slow=40；合约由上方选择决定，无需填写 instrument">
              <input
                value={value.paramsText}
                placeholder="fast=10, slow=40"
                onChange={(e) => set("paramsText", e.target.value)}
              />
            </Field>
          )}
        </>
      )}

      {!ctp && (
        <div className="grid cols-2">
          <Field label="起始日期" hint="可空">
            <input value={value.from} onChange={(e) => set("from", e.target.value)} />
          </Field>
          <Field label="结束日期" hint="可空">
            <input value={value.to} onChange={(e) => set("to", e.target.value)} />
          </Field>
        </div>
      )}

      {!ctp && (readiness.length > 0 || readinessErr) && (
        <p className={readinessErr ? "small down" : "muted small"}>
          {readiness
            .map((r) => {
              const status =
                r.level === "ok" ? "已就绪" : r.level === "warning" ? "有缺口/未更新" : "缺少数据";
              // error 的口径已在 readinessErr 里汇总，这里只补 warning / ok 的提示（如主连换月口径）。
              const notes =
                r.level !== "error" && r.messages.length > 0 ? `，${r.messages.join("；")}` : "";
              return `${r.dataset} ${status}（${r.bars} 根，${r.first ?? "-"} ~ ${r.last ?? "-"}）${notes}`;
            })
            .join("；")}
          {readinessErr ? ` ${readinessErr}` : ""}
        </p>
      )}

      {ctp && (
        <p className="muted small">实盘按 tick 驱动，不做历史数据校验；资金与持仓以柜台为准。</p>
      )}

      <div className={`grid ${ctp ? "" : "cols-2"}`}>
        <Field
          label="初始资金"
          hint={ctp ? "本地影子账本初值，登录后以柜台为准" : "元，空则用配置"}
        >
          <input
            value={value.initialBalance}
            placeholder="1000000"
            onChange={(e) => set("initialBalance", e.target.value)}
          />
        </Field>
        {!ctp && (
          <Field label="滑点" hint="tick，空则用配置">
            <input
              value={value.slippage}
              placeholder="1"
              onChange={(e) => set("slippage", e.target.value)}
            />
          </Field>
        )}
      </div>

      {session && (
        <p className="muted small">
          {ctp
            ? "实盘按订阅清单逐条下发 CTP 行情订阅，主力连续代码自动跳过；策略收 tick 驱动、下单走柜台，资金与持仓以柜台为准。策略与参数在下方「策略实例」中配置。"
            : "模拟盘按此周期与区间回放订阅清单，缺数据集的合约自动跳过；成交按 bar 撮合并计入滑点。策略与参数在下方「策略实例」中配置。"}
        </p>
      )}
    </div>
  );
}
