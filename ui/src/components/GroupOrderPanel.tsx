import { Fragment, useCallback, useEffect, useMemo, useState } from "react";

import { api } from "../api";
import { errorText, money, num, pct } from "../format";
import type {
  AggregateSnapshot,
  AllocationPolicy,
  GroupOrderInput,
  GroupOrderState,
  GroupProgress,
  InstrumentSpec,
  OrderType,
  SessionSummary,
} from "../types";
import { Card, Empty, ErrorBanner, Field, Stat, Tabs } from "../ui";

const STATE_TEXT: Record<GroupOrderState, string> = {
  pending: "待报",
  working: "进行中",
  filled: "全部成交",
  partial: "部分成交",
  cancelled: "已撤销",
  rejected: "已拒绝",
  mixed: "终态不一致",
};

const stateClass = (s: GroupOrderState): string =>
  s === "filled"
    ? "ok"
    : s === "rejected" || s === "mixed"
      ? "down"
      : s === "cancelled" || s === "partial"
        ? "warn"
        : "";

type PolicyKind = AllocationPolicy["kind"];

const POLICY_TEXT: Record<PolicyKind, string> = {
  equal_lots: "等手数",
  capital_ratio: "可用资金比例",
  position_delta: "净持仓配平",
  fixed_weights: "固定权重",
  manual: "逐户手数",
};

/** 需要逐户输入的策略：手数 / 目标净持仓 / 权重。 */
const perAccountLabel = (kind: PolicyKind): string | null =>
  kind === "manual" ? "逐户手数" : kind === "position_delta" ? "目标净持仓" : kind === "fixed_weights" ? "权重" : null;

/** 账户显示名：主会话未绑定账户时单独标注。 */
const displayName = (s: SessionSummary): string =>
  s.account_name ?? s.account_id ?? "主会话";

/** 可参与群组的账户：必须有账户标识（主会话无法参与一带多）。 */
const isGroupable = (s: SessionSummary): s is SessionSummary & { account_id: string } =>
  Boolean(s.account_id);

/**
 * 群组下单：把一笔父单按分配策略拆到多账户，并跟踪逐户子单与整组撤单。
 *
 * 分配与预检都在后端完成；本面板只负责采集参数、展示进度与聚合视图。
 */
export function GroupOrderPanel({ instruments }: { instruments: InstrumentSpec[] }) {
  const [sessions, setSessions] = useState<SessionSummary[]>([]);
  const [aggregate, setAggregate] = useState<AggregateSnapshot | null>(null);
  const [orders, setOrders] = useState<GroupProgress[]>([]);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [note, setNote] = useState("");

  const [instrument, setInstrument] = useState("");
  const [direction, setDirection] = useState<"buy" | "sell">("buy");
  const [offset, setOffset] = useState<GroupOrderInput["offset"]>("open");
  const [orderType, setOrderType] = useState<OrderType>("market");
  const [price, setPrice] = useState("");
  const [policyKind, setPolicyKind] = useState<PolicyKind>("equal_lots");
  const [totalQty, setTotalQty] = useState(1);
  const [picked, setPicked] = useState<string[]>([]);
  const [perAccount, setPerAccount] = useState<Record<string, string>>({});
  const [groupTag, setGroupTag] = useState("");
  const [expanded, setExpanded] = useState<string | null>(null);

  const refresh = useCallback(async () => {
    try {
      const [list, agg, group] = await Promise.all([
        api.listSessions(),
        api.aggregateSnapshot(),
        api.groupOrders(),
      ]);
      setSessions(list);
      setAggregate(agg);
      setOrders(group);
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

  const accounts = useMemo(() => sessions.filter(isGroupable), [sessions]);

  // 账户列表变化时清理已失效的勾选，避免提交时带上不存在的账户。
  useEffect(() => {
    const alive = new Set(accounts.map((a) => a.account_id));
    setPicked((prev) => prev.filter((name) => alive.has(name)));
  }, [accounts]);

  const toggle = (name: string) => {
    setPicked((prev) => (prev.includes(name) ? prev.filter((n) => n !== name) : [...prev, name]));
  };

  const needsPrice = orderType !== "market";
  const needsPerAccount = perAccountLabel(policyKind);

  const setPer = (name: string, value: string) => {
    setPerAccount((prev) => ({ ...prev, [name]: value }));
  };

  /** 逐户输入转成 number：空串按 0 处理，非法输入在提交前统一校验。 */
  const perValue = (name: string): number => Number(perAccount[name] ?? "0");

  const buildPolicy = (): AllocationPolicy => {
    switch (policyKind) {
      case "equal_lots":
        return { kind: "equal_lots" };
      case "capital_ratio":
        return { kind: "capital_ratio" };
      case "position_delta":
        return { kind: "position_delta" };
      case "fixed_weights":
        return {
          kind: "fixed_weights",
          weights: picked.map((account) => ({ account, weight: perValue(account) })),
        };
      case "manual":
        return { kind: "manual" };
    }
  };

  const submit = async () => {
    setError("");
    setNote("");
    if (!instrument.trim()) {
      setError("请先填写合约代码");
      return;
    }
    if (picked.length === 0) {
      setError("请至少勾选一个账户");
      return;
    }
    if (needsPrice && !(Number(price) > 0)) {
      setError("限价/FAK/FOK 需要填写有效委托价");
      return;
    }
    setBusy(true);
    try {
      const progress = await api.placeGroupOrder({
        instrument: instrument.trim(),
        direction,
        offset,
        price: needsPrice ? Number(price) : null,
        order_type: orderType,
        accounts: picked,
        policy: buildPolicy(),
        total_qty: needsPerAccount ? null : totalQty,
        per_account:
          policyKind === "manual"
            ? picked.map((account) => ({ account, qty: perValue(account) }))
            : null,
        target_positions:
          policyKind === "position_delta"
            ? picked.map((account) => ({ account, qty: perValue(account) }))
            : null,
        group_tag: groupTag.trim() || null,
      });
      setNote(
        `父单 ${progress.group_tag} ${STATE_TEXT[progress.state]}：计划 ${progress.total_qty} 手，已成交 ${progress.filled_qty} 手${
          progress.rejected.length > 0 ? `，拒绝 ${progress.rejected.length} 个账户` : ""
        }`,
      );
      setExpanded(progress.group_tag);
      await refresh();
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };

  const cancelGroup = async (tag: string) => {
    if (!window.confirm(`撤销父单 ${tag} 的全部活动子单？终态子单会被跳过。`)) return;
    setError("");
    try {
      const report = await api.cancelGroup(tag);
      setNote(
        `父单 ${report.group_tag}：已撤 ${report.canceled} 笔${
          report.failed.length > 0 ? `，失败：${report.failed.join("；")}` : ""
        }`,
      );
      await refresh();
    } catch (e) {
      setError(errorText(e));
    }
  };

  return (
    <>
      {error && <ErrorBanner message={error} onClose={() => setError("")} />}

      <Card
        dense
        title="全账户聚合"
        subtitle="权益、可用资金、保证金占用率与净持仓；按已接入会话汇总"
        actions={
          <button className="ghost small-btn" onClick={() => void refresh()}>
            刷新
          </button>
        }
      >
        {!aggregate || aggregate.accounts.length === 0 ? (
          <Empty text="没有已接入的账户会话" />
        ) : (
          <>
            <div
              style={{
                display: "grid",
                gridTemplateColumns: "repeat(auto-fit, minmax(11rem, 1fr))",
                gap: "0.64rem",
                marginBottom: "0.8rem",
              }}
            >
              <Stat label="总权益" value={money(aggregate.equity)} />
              <Stat label="可用资金" value={money(aggregate.available)} />
              <Stat label="保证金" value={money(aggregate.margin)} />
              <Stat label="占用率" value={pct(aggregate.risk_ratio_pct)} />
              <Stat
                label="净持仓 / 总持仓"
                value={`${aggregate.net_lots} / ${aggregate.gross_lots}`}
              />
              <Stat
                label="盈亏"
                value={money(aggregate.pnl)}
                tone={aggregate.pnl > 0 ? "up" : aggregate.pnl < 0 ? "down" : "plain"}
              />
            </div>
            <div className="table-wrap">
              <table>
                <thead>
                  <tr>
                    <th scope="col">账户</th>
                    <th scope="col">模式</th>
                    <th scope="col">状态</th>
                    <th scope="col">权益</th>
                    <th scope="col">可用</th>
                    <th scope="col">保证金</th>
                    <th scope="col">净持仓</th>
                    <th scope="col">盈亏</th>
                  </tr>
                </thead>
                <tbody>
                  {aggregate.accounts.map((a) => (
                    <tr key={a.account ?? "primary"}>
                      <td>{a.account_name ?? a.account ?? "主会话"}</td>
                      <td>{a.mode === "ctp" ? "实盘 CTP" : "模拟盘"}</td>
                      <td>
                        <span className={`tag ${a.running ? "ok" : ""}`}>
                          {a.running ? "运行中" : "未运行"}
                        </span>
                      </td>
                      <td className="mono">{money(a.equity)}</td>
                      <td className="mono">{money(a.available)}</td>
                      <td className="mono">{money(a.margin)}</td>
                      <td className="mono">{a.net_lots}</td>
                      <td className="mono">{money(a.pnl)}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          </>
        )}
      </Card>

      <Card
        dense
        title="群组下单"
        subtitle="一笔父单按分配策略拆到多账户；子单各自走风控与预检，软拒单只影响该账户"
      >
        {accounts.length === 0 ? (
          <Empty text="没有可参与群组的账户（请在交易台启动多个账户会话）" />
        ) : (
          <>
            <div className="row gap" style={{ alignItems: "flex-end", flexWrap: "wrap" }}>
              <Field label="合约">
                {instruments.length > 0 ? (
                  <select value={instrument} onChange={(e) => setInstrument(e.target.value)}>
                    <option value="">选择合约</option>
                    {instruments.map((i) => (
                      <option key={i.id} value={i.id}>
                        {i.id}
                      </option>
                    ))}
                  </select>
                ) : (
                  <input
                    value={instrument}
                    onChange={(e) => setInstrument(e.target.value)}
                    placeholder="如 SHFE.rb2601"
                  />
                )}
              </Field>
              <Field label="方向">
                <Tabs
                  items={[
                    { key: "buy", label: "买入" },
                    { key: "sell", label: "卖出" },
                  ]}
                  value={direction}
                  onChange={setDirection}
                />
              </Field>
              <Field label="开平">
                <select
                  value={offset}
                  onChange={(e) => setOffset(e.target.value as GroupOrderInput["offset"])}
                >
                  <option value="open">开仓</option>
                  <option value="close">平仓</option>
                  <option value="close_today">平今</option>
                  <option value="close_yesterday">平昨</option>
                </select>
              </Field>
              <Field label="类型">
                <select value={orderType} onChange={(e) => setOrderType(e.target.value as OrderType)}>
                  <option value="market">市价</option>
                  <option value="limit">限价</option>
                  <option value="fak">FAK</option>
                  <option value="fok">FOK</option>
                </select>
              </Field>
              {needsPrice && (
                <Field label="委托价" hint="元">
                  <input
                    inputMode="decimal"
                    value={price}
                    onChange={(e) => setPrice(e.target.value)}
                    placeholder="0.00"
                  />
                </Field>
              )}
              <Field label="分配策略">
                <select
                  value={policyKind}
                  onChange={(e) => setPolicyKind(e.target.value as PolicyKind)}
                >
                  {(Object.keys(POLICY_TEXT) as PolicyKind[]).map((k) => (
                    <option key={k} value={k}>
                      {POLICY_TEXT[k]}
                    </option>
                  ))}
                </select>
              </Field>
              {!needsPerAccount && (
                <Field label="总手数">
                  <input
                    type="number"
                    min={1}
                    value={totalQty}
                    onChange={(e) => setTotalQty(Number(e.target.value) || 0)}
                  />
                </Field>
              )}
              <Field label="父单标签" hint="留空自动生成">
                <input
                  value={groupTag}
                  onChange={(e) => setGroupTag(e.target.value)}
                  placeholder="grp-…"
                />
              </Field>
            </div>

            <div className="hr" />

            <div className="table-wrap">
              <table>
                <thead>
                  <tr>
                    <th scope="col">参与</th>
                    <th scope="col">账户</th>
                    <th scope="col">模式</th>
                    <th scope="col">状态</th>
                    {needsPerAccount && <th scope="col">{needsPerAccount}</th>}
                  </tr>
                </thead>
                <tbody>
                  {accounts.map((a) => (
                    <tr key={a.account_id}>
                      <td>
                        <input
                          type="checkbox"
                          aria-label={`参与 ${displayName(a)}`}
                          checked={picked.includes(a.account_id)}
                          onChange={() => toggle(a.account_id)}
                        />
                      </td>
                      <td>
                        <b>{displayName(a)}</b>
                        {a.account_name && a.account_name !== a.account_id && (
                          <span className="muted small">（{a.account_id}）</span>
                        )}
                      </td>
                      <td>{a.mode === "ctp" ? "实盘 CTP" : "模拟盘"}</td>
                      <td>
                        <span className={`tag ${a.running ? "ok" : ""}`}>
                          {a.running ? "运行中" : "未运行"}
                        </span>
                      </td>
                      {needsPerAccount && (
                        <td>
                          <input
                            type="number"
                            step={policyKind === "fixed_weights" ? 1 : 1}
                            value={perAccount[a.account_id] ?? ""}
                            disabled={!picked.includes(a.account_id)}
                            onChange={(e) => setPer(a.account_id, e.target.value)}
                            placeholder={policyKind === "fixed_weights" ? "权重" : "0"}
                            aria-label={`${displayName(a)} ${needsPerAccount}`}
                          />
                        </td>
                      )}
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>

            <p className="muted small">
              {policyKind === "equal_lots"
                ? "等手数：总手数按账户数均分，余数优先给靠前账户。"
                : policyKind === "capital_ratio"
                  ? "资金比例：按各账户可用资金占比分配，可用资金为 0 的账户分配 0 手。"
                  : policyKind === "position_delta"
                    ? "净持仓配平：逐户填写目标净持仓（空头为负），方向与父单相反时整单拒绝。"
                    : policyKind === "fixed_weights"
                      ? "固定权重：按逐户权重归一后分配，总手数不变。"
                      : "逐户手数：按填写的数值逐户下单，总量为各户之和。"}
            </p>

            <div className="row gap">
              <button className="primary" disabled={busy} onClick={() => void submit()}>
                {busy ? "提交中…" : `提交群组单（${picked.length} 户）`}
              </button>
              <span className="muted small">
                {note || "提交前请确认各账户会话已启动，未运行的账户会在预检阶段被拒绝。"}
              </span>
            </div>
          </>
        )}
      </Card>

      <Card
        dense
        flush
        title="父单进度"
        subtitle="按标签升序；子单状态来自各账户会话快照，每 3 秒刷新"
        actions={
          <button className="ghost small-btn" onClick={() => void refresh()}>
            刷新
          </button>
        }
      >
        {orders.length === 0 ? (
          <Empty text="本进程内还没有群组单" />
        ) : (
          <div className="table-wrap">
            <table>
              <thead>
                <tr>
                  <th scope="col">父单</th>
                  <th scope="col">状态</th>
                  <th scope="col">成交进度</th>
                  <th scope="col">子单</th>
                  <th scope="col">拒绝</th>
                  <th scope="col">操作</th>
                </tr>
              </thead>
              <tbody>
                {orders.map((p) => {
                  const done = p.state === "filled" || p.state === "cancelled" || p.state === "rejected";
                  const ratio = p.total_qty > 0 ? (p.filled_qty / p.total_qty) * 100 : 0;
                  return (
                    <Fragment key={p.group_tag}>
                      <tr>
                        <td className="mono">{p.group_tag}</td>
                        <td>
                          <span className={`tag ${stateClass(p.state)}`}>{STATE_TEXT[p.state]}</span>
                        </td>
                        <td className="mono">
                          {p.filled_qty}/{p.total_qty}
                          <span className="muted small">（{num(ratio, 0)}%）</span>
                        </td>
                        <td>{p.children.length} 户</td>
                        <td title={p.rejected.map((r) => `${r.account}：${r.reason}`).join("\n")}>
                          {p.rejected.length}
                        </td>
                        <td>
                          <div className="row gap">
                            <button
                              className="link"
                              onClick={() =>
                                setExpanded((prev) => (prev === p.group_tag ? null : p.group_tag))
                              }
                            >
                              {expanded === p.group_tag ? "收起" : "明细"}
                            </button>
                            <button
                              className="link"
                              disabled={done}
                              onClick={() => void cancelGroup(p.group_tag)}
                            >
                              整组撤单
                            </button>
                          </div>
                        </td>
                      </tr>
                      {expanded === p.group_tag && (
                        <tr>
                          <td colSpan={6}>
                            <div className="table-wrap">
                              <table>
                                <thead>
                                  <tr>
                                    <th scope="col">账户</th>
                                    <th scope="col">状态</th>
                                    <th scope="col">手数</th>
                                    <th scope="col">已成交</th>
                                    <th scope="col">单号</th>
                                    <th scope="col">说明</th>
                                  </tr>
                                </thead>
                                <tbody>
                                  {p.children.map((c) => (
                                    <tr key={`${p.group_tag}-${c.account}`}>
                                      <td>{c.account}</td>
                                      <td>
                                        <span className={`tag ${stateClass(c.state)}`}>
                                          {STATE_TEXT[c.state]}
                                        </span>
                                      </td>
                                      <td className="mono">{c.qty}</td>
                                      <td className="mono">{c.filled_qty}</td>
                                      <td className="mono">{c.order_id ?? "-"}</td>
                                      <td className="muted small">{c.reason ?? "-"}</td>
                                    </tr>
                                  ))}
                                  {p.rejected.map((r) => (
                                    <tr key={`${p.group_tag}-rej-${r.account}`}>
                                      <td>{r.account}</td>
                                      <td>
                                        <span className="tag down">已拒绝</span>
                                      </td>
                                      <td className="mono">0</td>
                                      <td className="mono">0</td>
                                      <td className="mono">-</td>
                                      <td className="muted small">
                                        {r.source === "precheck" ? "预检" : "软拒单"}：{r.reason}
                                      </td>
                                    </tr>
                                  ))}
                                </tbody>
                              </table>
                            </div>
                          </td>
                        </tr>
                      )}
                    </Fragment>
                  );
                })}
              </tbody>
            </table>
          </div>
        )}
      </Card>
    </>
  );
}
