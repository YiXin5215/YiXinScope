import { useEffect, useState } from "react";
import { api } from "../api";
import { errorText } from "../format";
import { Icon } from "../icons";
import type { AccountConfig, AppConfig } from "../types";
import { ErrorBanner, Field, useFocusTrap } from "../ui";

const LOCAL = "__local__";

const emptyAccount = (): AccountConfig => ({
  name: "新账户",
  broker_id: "",
  user_id: "",
  password: "",
  password_env: null,
  app_id: "",
  auth_code: "",
  auth_code_env: null,
  product_info: "",
  investor_id: "",
  md_front: "tcp://",
  td_front: "tcp://",
  production_mode: false,
  record_market_data: true,
  enabled: true,
  color: null,
  risk: null,
  node: null,
});

/** 行情源弹窗：选择行情与交易共用的 CTP 账户，并可新增/编辑/删除。 */
export function AccountManager({
  defaultSource,
  onConfirm,
}: {
  defaultSource: string;
  /** 返回 false 表示取消切换（例如用户拒绝中断当前会话），弹窗保持打开。 */
  onConfirm: (source: string) => boolean | Promise<boolean>;
}) {
  const [config, setConfig] = useState<AppConfig | null>(null);
  const [ready, setReady] = useState(false);
  const [sel, setSel] = useState(defaultSource || LOCAL);
  const [expanded, setExpanded] = useState<number | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [message, setMessage] = useState("");
  // 强制选择弹窗：不能 Esc 关闭，但焦点必须留在弹窗内。
  const trapRef = useFocusTrap<HTMLDivElement>();

  useEffect(() => {
    void api
      .loadConfig()
      .then((cfg) => {
        setConfig(cfg);
        const enabled = cfg.accounts.filter((a) => a.enabled);
        if (defaultSource === LOCAL || enabled.some((a) => a.name === defaultSource)) {
          setSel(defaultSource || LOCAL);
        } else if (enabled.length > 0) {
          setSel(enabled[0].name);
        } else {
          setSel(LOCAL);
        }
      })
      .catch((e) => setError(errorText(e)))
      .finally(() => setReady(true));
  }, [defaultSource]);

  const setAccount = (index: number, patch: Partial<AccountConfig>) => {
    if (!config) return;
    const accounts = config.accounts.map((a, i) => (i === index ? { ...a, ...patch } : a));
    setConfig({ ...config, accounts });
  };

  const addAccount = () => {
    if (!config) return;
    const next = [...config.accounts, emptyAccount()];
    setConfig({ ...config, accounts: next });
    setExpanded(next.length - 1);
  };

  const removeAccount = (index: number) => {
    if (!config) return;
    const accounts = config.accounts.filter((_, i) => i !== index);
    setConfig({ ...config, accounts });
    if (expanded === index) setExpanded(null);
  };

  const save = async () => {
    if (!config) return;
    setBusy(true);
    setError("");
    setMessage("");
    try {
      await api.saveConfig(config);
      setMessage("账户已保存到 config/app.toml");
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };

  const enter = async () => {
    if (!config) {
      await onConfirm(sel);
      return;
    }
    setBusy(true);
    setError("");
    try {
      await api.saveConfig(config);
      if (!(await onConfirm(sel))) setBusy(false);
    } catch (e) {
      setError(errorText(e));
      setBusy(false);
    }
  };

  return (
    <div className="modal-mask">
      <div
        className="modal account-modal"
        ref={trapRef}
        role="dialog"
        aria-modal="true"
        aria-labelledby="account-title"
        tabIndex={-1}
      >
        <div className="modal-title-row">
          <h2 id="account-title">行情源</h2>
          <span className="muted small">行情与交易共用同一账户，选择后全局生效</span>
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

        {!ready ? (
          <p className="muted small">读取账户中…</p>
        ) : (
          <>
            <div className="source-list account-list">
              {(config?.accounts ?? []).map((a, i) => (
                <div className="account-item" key={i}>
                  <div
                    className={`source-item ${sel === a.name ? "active" : ""}`}
                    onClick={() => setSel(a.name)}
                    role="button"
                    tabIndex={0}
                    onKeyDown={(e) => {
                      if (e.key === "Enter" || e.key === " ") {
                        e.preventDefault();
                        setSel(a.name);
                      }
                    }}
                  >
                    <span className="account-left">
                      <span className="account-radio">
                        {sel === a.name ? <Icon name="check" size={14} /> : null}
                      </span>
                      <span className="account-meta">
                        <span className="mono">{a.name || "未命名"}</span>
                        <span className="muted small source-hint">
                          {a.md_front || "未配置行情前置"} · {a.enabled ? "启用" : "停用"}
                          {a.production_mode ? " · 实盘" : ""}
                          {a.record_market_data ? "" : " · 不落盘"}
                          {a.node ? ` · 节点 ${a.node}` : ""}
                        </span>
                      </span>
                    </span>
                    <button
                      className="ghost"
                      onClick={(e) => {
                        e.stopPropagation();
                        setExpanded(expanded === i ? null : i);
                      }}
                    >
                      {expanded === i ? "收起" : "编辑"}
                    </button>
                  </div>

                  {expanded === i && (
                    <div className="account-edit">
                      <div className="grid cols-2">
                        <Field label="名称">
                          <input value={a.name} onChange={(e) => setAccount(i, { name: e.target.value })} />
                        </Field>
                        <Field label="BrokerID">
                          <input
                            value={a.broker_id}
                            onChange={(e) => setAccount(i, { broker_id: e.target.value })}
                          />
                        </Field>
                        <Field label="UserID">
                          <input
                            value={a.user_id}
                            onChange={(e) => setAccount(i, { user_id: e.target.value })}
                          />
                        </Field>
                        <Field label="密码" hint="声明环境变量后保存会清空明文">
                          <input
                            type="password"
                            value={a.password}
                            onChange={(e) => setAccount(i, { password: e.target.value })}
                          />
                        </Field>
                        <Field label="密码环境变量" hint="如 YIXIN_CTP_PW_LIVE_1080">
                          <input
                            value={a.password_env ?? ""}
                            placeholder="YIXIN_CTP_PASSWORD"
                            onChange={(e) => setAccount(i, { password_env: e.target.value || null })}
                          />
                        </Field>
                        <Field label="AppID">
                          <input value={a.app_id} onChange={(e) => setAccount(i, { app_id: e.target.value })} />
                        </Field>
                        <Field label="AuthCode">
                          <input
                            value={a.auth_code}
                            onChange={(e) => setAccount(i, { auth_code: e.target.value })}
                          />
                        </Field>
                        <Field label="认证码环境变量" hint="可空">
                          <input
                            value={a.auth_code_env ?? ""}
                            placeholder="YIXIN_CTP_AUTH_CODE"
                            onChange={(e) => setAccount(i, { auth_code_env: e.target.value || null })}
                          />
                        </Field>
                        <Field label="ProductInfo">
                          <input
                            value={a.product_info}
                            onChange={(e) => setAccount(i, { product_info: e.target.value })}
                          />
                        </Field>
                        <Field label="InvestorID" hint="可空">
                          <input
                            value={a.investor_id}
                            onChange={(e) => setAccount(i, { investor_id: e.target.value })}
                          />
                        </Field>
                        <Field label="行情前置">
                          <input value={a.md_front} onChange={(e) => setAccount(i, { md_front: e.target.value })} />
                        </Field>
                        <Field label="交易前置">
                          <input value={a.td_front} onChange={(e) => setAccount(i, { td_front: e.target.value })} />
                        </Field>
                        <Field label="实盘前置">
                          <select
                            value={a.production_mode ? "true" : "false"}
                            onChange={(e) => setAccount(i, { production_mode: e.target.value === "true" })}
                          >
                            <option value="false">否（SimNow/测评）</option>
                            <option value="true">是</option>
                          </select>
                        </Field>
                        <Field label="行情落盘" hint="7×24 仿真源建议不落盘">
                          <select
                            value={a.record_market_data ? "true" : "false"}
                            onChange={(e) =>
                              setAccount(i, { record_market_data: e.target.value === "true" })
                            }
                          >
                            <option value="true">落盘（tick + 1m K 线）</option>
                            <option value="false">不落盘（仅推送展示）</option>
                          </select>
                        </Field>
                        <Field label="启用">
                          <select
                            value={a.enabled ? "true" : "false"}
                            onChange={(e) => setAccount(i, { enabled: e.target.value === "true" })}
                          >
                            <option value="true">启用</option>
                            <option value="false">停用</option>
                          </select>
                        </Field>
                        <Field
                          label="交易节点"
                          hint={
                            a.node
                              ? "柜台连接与行情都从该节点出口出去"
                              : "在主控本机直连柜台"
                          }
                        >
                          <select
                            value={a.node ?? ""}
                            onChange={(e) => setAccount(i, { node: e.target.value || null })}
                          >
                            <option value="">本机直连</option>
                            {(config?.nodes ?? [])
                              .filter((n) => n.enabled)
                              .map((n) => (
                                <option key={n.id} value={n.id}>
                                  {n.id}
                                  {n.egress_ip ? `（${n.egress_ip}）` : ""}
                                </option>
                              ))}
                          </select>
                        </Field>
                      </div>
                      <div className="hr" />
                      <button className="danger" onClick={() => removeAccount(i)}>
                        删除账户
                      </button>
                    </div>
                  )}
                </div>
              ))}

              <button className="ghost" onClick={addAccount} disabled={!config}>
                <Icon name="plus" size={15} /> 新增账户
              </button>

              <div
                className={`source-item ${sel === LOCAL ? "active" : ""}`}
                onClick={() => setSel(LOCAL)}
                role="button"
                tabIndex={0}
                onKeyDown={(e) => {
                  if (e.key === "Enter" || e.key === " ") {
                    e.preventDefault();
                    setSel(LOCAL);
                  }
                }}
              >
                <span className="account-left">
                  <span className="account-radio">{sel === LOCAL ? <Icon name="check" size={14} /> : null}</span>
                  <span className="account-meta">
                    <span>仅本地数据</span>
                    <span className="muted small source-hint">不连接 CTP，只浏览已落库行情</span>
                  </span>
                </span>
              </div>
            </div>

            <div className="modal-foot">
              <button className="ghost" onClick={() => void save()} disabled={busy || !config}>
                保存账户
              </button>
              <button className="primary" onClick={() => void enter()} disabled={busy}>
                应用行情源
              </button>
            </div>
          </>
        )}
      </div>
    </div>
  );
}
