import { useEffect, useState } from "react";
import { api } from "../api";
import { errorText } from "../format";
import type {
  SessionSummary,
  StrategyInfo,
  StrategyInstanceSpec,
  StrategyInstanceView,
  StrategyRef,
} from "../types";
import { Field } from "../ui";

/** 参数草稿：数值以字符串形态编辑，应用时统一校验。 */
type ParamDraft = Record<string, string>;

const draftOf = (slot: StrategyInstanceView): ParamDraft =>
  Object.fromEntries(Object.entries(slot.params).map(([k, v]) => [k, String(v)]));

/** 单个策略实例：状态徽标 + 参数表（可直接改，应用后重建）+ 实时绩效。 */
function InstanceCard(props: {
  slot: StrategyInstanceView;
  running: boolean;
  busy: boolean;
  /** 所属账户：多账户下实例命令需带账户定位会话。 */
  account?: string | null;
  onAct: (fn: () => Promise<unknown>) => void;
}) {
  const { slot, running, busy, account, onAct } = props;
  const [draft, setDraft] = useState<ParamDraft>(() => draftOf(slot));
  const [paramErr, setParamErr] = useState("");
  const signature = JSON.stringify(slot.params);

  // 生效参数被外部改变（重载/快照刷新）时同步草稿；签名不变则不覆盖正在编辑的输入。
  useEffect(() => {
    setDraft(draftOf(slot));
    setParamErr("");
  }, [signature]);

  const keys = Object.keys(slot.params);
  // 按数值而非文本比较，避免「5」与「5.0」被误判为修改。
  const dirty = keys.some((k) => {
    const text = (draft[k] ?? "").trim();
    return text === "" || Number(text) !== slot.params[k];
  });

  const apply = () => {
    const next: Record<string, number> = {};
    for (const k of keys) {
      const n = Number((draft[k] ?? "").trim());
      if (!Number.isFinite(n)) {
        setParamErr(`参数 ${k} 需要是数字`);
        return;
      }
      next[k] = n;
    }
    setParamErr("");
    onAct(() => api.setInstanceParams(slot.id, next, account));
  };

  const remove = () => {
    if (window.confirm(`删除实例「${slot.name}」？（不影响已持久化配置外的数据）`)) {
      onAct(() => api.removeInstance(slot.id, account));
    }
  };

  return (
    <article className={`instance-card${slot.enabled ? "" : " off"}`}>
      <header className="instance-head">
        <span className="instance-id mono">#{slot.id}</span>
        <strong className="instance-name">{slot.name}</strong>
        <span className={`tag ${slot.enabled ? "ok" : ""}`}>
          {slot.enabled ? "运行" : "已停用"}
        </span>
        <span className="muted small instance-desc">{slot.desc || "-"}</span>
        <span className="instance-actions">
          <button
            className="cell-btn"
            disabled={busy || !running}
            onClick={() => onAct(() => api.setInstanceEnabled(slot.id, !slot.enabled, account))}
            title={slot.enabled ? "暂停接收行情事件" : "重新参与事件驱动"}
          >
            {slot.enabled ? "停用" : "启用"}
          </button>
          <button
            className="cell-btn"
            disabled={busy || !running}
            onClick={() => onAct(() => api.reloadInstance(slot.id, account))}
            title="按最新脚本与参数重建实例（统计清零）"
          >
            重载
          </button>
          <button
            className="cell-btn"
            disabled={busy}
            onClick={remove}
            title="从会话移除实例"
          >
            删除
          </button>
        </span>
      </header>

      {slot.last_error && (
        <p className="instance-error small" title={slot.last_error}>
          实例已因报错自动停用：{slot.last_error}（修好脚本后点「重载」恢复）
        </p>
      )}

      <div className="instance-body">
        <section className="instance-params">
          <div className="instance-label">参数</div>
          {keys.length === 0 ? (
            <p className="muted small">该策略未暴露可调参数</p>
          ) : (
            <div className="param-grid">
              {keys.map((k) => (
                <label className="param-cell" key={k}>
                  <span className="param-name" title={k}>
                    {k}
                  </span>
                  <input
                    className="param-input"
                    value={draft[k] ?? ""}
                    disabled={busy || !running}
                    onChange={(e) => setDraft((d) => ({ ...d, [k]: e.target.value }))}
                  />
                </label>
              ))}
            </div>
          )}
          <div className="param-actions">
            <button
              className="primary small-btn"
              disabled={busy || !running || !dirty}
              onClick={apply}
              title="按新参数重建实例：指标重新预热、实例统计清零"
            >
              应用参数
            </button>
            <button
              className="small-btn"
              disabled={busy || !dirty}
              onClick={() => {
                setDraft(draftOf(slot));
                setParamErr("");
              }}
            >
              还原
            </button>
            {dirty && <span className="muted small">应用会重建实例并清零统计</span>}
          </div>
          {paramErr && <p className="small down">{paramErr}</p>}
        </section>

        <section className="instance-stats">
          <div className="instance-label">实时状态</div>
          <dl className="instance-kv">
            <div>
              <dt>成交</dt>
              <dd className="mono">{slot.trade_count}</dd>
            </div>
            <div>
              <dt>已实现</dt>
              <dd className={`mono ${slot.realized >= 0 ? "up" : "down"}`}>
                {slot.realized.toFixed(2)}
              </dd>
            </div>
            <div>
              <dt>手续费</dt>
              <dd className="mono">{slot.commission.toFixed(2)}</dd>
            </div>
            <div>
              <dt>净贡献</dt>
              <dd className={`mono ${slot.net >= 0 ? "up" : "down"}`}>{slot.net.toFixed(2)}</dd>
            </div>
            <div>
              <dt>最后活跃</dt>
              <dd className="mono">
                {slot.last_active ? slot.last_active.replace("T", " ").slice(0, 16) : "-"}
              </dd>
            </div>
          </dl>
        </section>

        <section className="instance-vars">
          <div className="instance-label">运行变量（只读）</div>
          {slot.variables.length === 0 ? (
            <p className="muted small">该策略暂未上报运行变量</p>
          ) : (
            <dl className="instance-kv">
              {slot.variables.map(([k, v]) => (
                <div key={k}>
                  <dt title={k}>{k}</dt>
                  <dd className="mono" title={v}>
                    {v}
                  </dd>
                </div>
              ))}
            </dl>
          )}
        </section>
      </div>
    </article>
  );
}

/** 多策略实例管理：实例列表（实时绩效 / 启停 / 热加载 / 删除）+ 添加表单。

多个实例共享同一会话账户与风控；单实例出错只停用自身，其余实例继续运行。
实例配置持久化到 `config/instances.json`，会话重启后自动恢复。
 */
export function InstancesPanel(props: {
  running: boolean;
  instances: StrategyInstanceView[];
  strategies: StrategyInfo[];
  /** 所属账户：多账户下实例命令需带账户定位会话。 */
  account?: string | null;
  /** 任一实例变更后回调：刷新会话快照。 */
  onChanged: () => void;
}) {
  const { running, instances, strategies, account, onChanged } = props;
  const [adding, setAdding] = useState(false);
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState("");
  // 添加表单：实例名 + 策略（脚本或双均线）+ 合约 + 参数覆盖
  const [name, setName] = useState("");
  const [kind, setKind] = useState<"script" | "sma_cross">("script");
  const [scriptName, setScriptName] = useState(strategies[0]?.name ?? "");
  const [fast, setFast] = useState(5);
  const [slow, setSlow] = useState(20);
  const [lots, setLots] = useState(1);
  const [instrumentsText, setInstrumentsText] = useState("");
  const [paramsText, setParamsText] = useState("");
  // M1 模板批量应用：用上方表单作为模板，套用到多个账户。
  const [templateOpen, setTemplateOpen] = useState(false);
  const [sessions, setSessions] = useState<SessionSummary[]>([]);
  const [targets, setTargets] = useState<string[]>([]);
  const [scaleParam, setScaleParam] = useState("");
  const [factor, setFactor] = useState(1);
  const [templateNote, setTemplateNote] = useState("");

  /** 参数覆盖：空串表示不覆盖；JSON 对象，值可以是数字或文本（脚本参数）。 */
  const parseParams = (text: string): Record<string, number | string> | null => {
    const t = text.trim();
    if (!t) return {};
    try {
      const obj = JSON.parse(t) as Record<string, unknown>;
      for (const v of Object.values(obj)) {
        if (typeof v === "number") {
          if (!Number.isFinite(v)) return null;
        } else if (typeof v !== "string") {
          return null;
        }
      }
      return obj as Record<string, number | string>;
    } catch {
      return null;
    }
  };

  const instruments = () =>
    instrumentsText
      .split(/[,，\s]+/)
      .map((s) => s.trim())
      .filter(Boolean);

  const act = async (fn: () => Promise<unknown>) => {
    setBusy(true);
    setErr("");
    try {
      await fn();
      onChanged();
    } catch (e) {
      setErr(errorText(e));
    } finally {
      setBusy(false);
    }
  };

  const submit = () => {
    if (!name.trim()) return setErr("实例名不能为空");
    const insts = instruments();
    if (insts.length === 0) return setErr("至少填写一个合约（须在会话订阅清单内）");
    const params = parseParams(paramsText);
    if (params === null) return setErr("参数覆盖须为 JSON 对象，值只能是数字或文本");
    const strategy: StrategyRef =
      kind === "script"
        ? { kind: "script", name: scriptName }
        : { kind: "sma_cross", fast, slow, lots };
    const spec: StrategyInstanceSpec = {
      name: name.trim(),
      strategy,
      instruments: insts,
      params,
      enabled: true,
      group: null,
    };
    void act(async () => {
      await api.addInstance(spec, account);
      setName("");
      setParamsText("");
      setInstrumentsText("");
      setAdding(false);
    });
  };

  /** 打开模板面板时拉取账户清单：只有已接入的账户才能套用模板。 */
  const openTemplate = async () => {
    setTemplateOpen((v) => !v);
    setTemplateNote("");
    try {
      const list = await api.listSessions();
      setSessions(list);
      setTargets((prev) =>
        prev.filter((name) => list.some((s) => s.account_id === name)),
      );
    } catch (e) {
      setErr(errorText(e));
    }
  };

  /** 模板 = 上方「添加实例」表单：策略、合约、参数完全一致。 */
  const applyTemplate = () => {
    if (!name.trim()) return setErr("实例名不能为空（模板用该名字在各账户建实例）");
    const insts = instruments();
    if (insts.length === 0) return setErr("至少填写一个合约");
    const params = parseParams(paramsText);
    if (params === null) return setErr("参数覆盖须为 JSON 对象，值只能是数字或文本");
    if (targets.length === 0) return setErr("至少勾选一个目标账户");
    const strategy: StrategyRef =
      kind === "script"
        ? { kind: "script", name: scriptName }
        : { kind: "sma_cross", fast, slow, lots };
    void act(async () => {
      const report = await api.applyStrategyTemplate({
        spec: {
          name: name.trim(),
          strategy,
          instruments: insts,
          params,
          enabled: true,
          group: null,
        },
        accounts: targets,
        scale_param: scaleParam.trim() || null,
        factor,
      });
      setTemplateNote(
        `已应用 ${report.applied.length} 个账户${
          report.failed.length > 0 ? `；失败：${report.failed.join("；")}` : ""
        }`,
      );
    });
  };

  const groupable = sessions.filter((s): s is SessionSummary & { account_id: string } =>
    Boolean(s.account_id),
  );

  return (
    <div>
      <div className="row gap" style={{ justifyContent: "space-between", alignItems: "center" }}>
        <span className="muted small">
          实例合约须在会话订阅清单内（主合约 + 自选 + 已保存实例）；实例全部手动添加，新增合约先加入自选再重启会话
        </span>
        <button className="ghost small-btn" onClick={() => setAdding((v) => !v)} disabled={!running}>
          {adding ? "收起" : "添加实例"}
        </button>
        <button className="ghost small-btn" onClick={() => void openTemplate()}>
          {templateOpen ? "收起模板" : "模板批量应用"}
        </button>
      </div>
      {!running && <p className="muted small">启动会话后可添加或调整策略实例。</p>}
      {err && (
        <div className="banner error">
          <span>{err}</span>
        </div>
      )}

      {adding && running && (
        <div className="row gap" style={{ flexWrap: "wrap", alignItems: "flex-end" }}>
          <Field label="实例名">
            <input value={name} onChange={(e) => setName(e.target.value)} placeholder="如 双均线-螺纹" />
          </Field>
          <Field label="策略">
            <select value={kind} onChange={(e) => setKind(e.target.value as "script" | "sma_cross")}>
              <option value="script">脚本策略</option>
              <option value="sma_cross">内置双均线</option>
            </select>
          </Field>
          {kind === "script" ? (
            <Field label="脚本">
              <select value={scriptName} onChange={(e) => setScriptName(e.target.value)}>
                {strategies.length === 0 && <option value="">（strategies 目录为空）</option>}
                {strategies.map((s) => (
                  <option key={s.name} value={s.name}>
                    {s.name}
                  </option>
                ))}
              </select>
            </Field>
          ) : (
            <>
              <Field label="快线">
                <input
                  type="number"
                  min={1}
                  value={fast}
                  onChange={(e) => setFast(Number(e.target.value))}
                  style={{ width: "5.6rem" }}
                />
              </Field>
              <Field label="慢线">
                <input
                  type="number"
                  min={2}
                  value={slow}
                  onChange={(e) => setSlow(Number(e.target.value))}
                  style={{ width: "5.6rem" }}
                />
              </Field>
              <Field label="手数">
                <input
                  type="number"
                  min={1}
                  value={lots}
                  onChange={(e) => setLots(Number(e.target.value))}
                  style={{ width: "4.8rem" }}
                />
              </Field>
            </>
          )}
          <Field label="合约（逗号分隔）" hint="须在自选或已保存实例中，会话启动时自动并入订阅清单">
            <input
              value={instrumentsText}
              onChange={(e) => setInstrumentsText(e.target.value)}
              placeholder="如 SHFE.rb2601"
              style={{ width: "17.6rem" }}
            />
          </Field>
          <Field label="参数覆盖（JSON，可空）" hint='如 {"n": 20}；合约由上面「合约」决定，无需写 instrument'>
            <input
              value={paramsText}
              onChange={(e) => setParamsText(e.target.value)}
              placeholder='{"n": 20}'
              style={{ width: "12.8rem" }}
            />
          </Field>
          <button className="primary small-btn" onClick={() => void submit()} disabled={busy}>
            添加
          </button>
        </div>
      )}

      {templateOpen && (
        <div className="instance-template">
          <p className="muted small">
            M1 模板：用上方表单的策略、合约与参数在各账户各建一个独立实例，不跨账户下单；
            选择缩放参数后按「本账户可用资金 / 目标账户最大可用」× 系数缩放该参数。
          </p>
          {groupable.length === 0 ? (
            <p className="muted small">没有可套用的账户会话（请先在交易台启动多个账户会话）。</p>
          ) : (
            <>
              <div className="row gap" style={{ flexWrap: "wrap", alignItems: "flex-end" }}>
                <Field label="目标账户">
                  <div className="row gap" style={{ flexWrap: "wrap" }}>
                    {groupable.map((s) => {
                      const label = s.account_name ?? s.account_id;
                      return (
                        <label className="tag" key={s.account_id} title={s.running ? "运行中" : "未运行"}>
                          <input
                            type="checkbox"
                            aria-label={`应用到 ${label}`}
                            checked={targets.includes(s.account_id)}
                            onChange={() =>
                              setTargets((prev) =>
                                prev.includes(s.account_id)
                                  ? prev.filter((n) => n !== s.account_id)
                                  : [...prev, s.account_id],
                              )
                            }
                          />
                          {label}
                        </label>
                      );
                    })}
                  </div>
                </Field>
                <Field label="缩放参数名" hint="留空则同参数">
                  <input
                    value={scaleParam}
                    onChange={(e) => setScaleParam(e.target.value)}
                    placeholder="如 lots"
                    style={{ width: "8rem" }}
                  />
                </Field>
                <Field label="缩放系数">
                  <input
                    type="number"
                    min={0.01}
                    step={0.1}
                    value={factor}
                    onChange={(e) => setFactor(Number(e.target.value) || 0)}
                    style={{ width: "5.6rem" }}
                  />
                </Field>
                <button className="primary small-btn" disabled={busy} onClick={applyTemplate}>
                  应用到 {targets.length} 个账户
                </button>
              </div>
              {templateNote && <p className="muted small">{templateNote}</p>}
            </>
          )}
        </div>
      )}

      {instances.length === 0 ? (
        <p className="muted small">暂无实例：启动会话后点「添加实例」手动添加（实例号从 1 起）。</p>
      ) : (
        <div className="instance-list">
          {instances.map((s) => (
            <InstanceCard
              key={s.id}
              slot={s}
              running={running}
              busy={busy}
              account={account}
              onAct={(fn) => void act(fn)}
            />
          ))}
        </div>
      )}
    </div>
  );
}
