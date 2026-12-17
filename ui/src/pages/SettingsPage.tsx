import { useEffect, useState } from "react";
import { api } from "../api";
import { CompliancePanel } from "../components/CompliancePanel";
import { errorText } from "../format";
import type { AppConfig, AppInfo, NodeConfig, RuntimeMetrics, SystemHealth } from "../types";
import { Card, Empty, ErrorBanner, Field, Stat } from "../ui";
import { applyZoom, loadZoom, ZOOM_STEPS, type ZoomLevel } from "../uiZoom";

export default function SettingsPage() {
  const [config, setConfig] = useState<AppConfig | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [message, setMessage] = useState("");
  /** 应用元数据：报送封面字段（包大小/AppID/柜台）只读展示。 */
  const [info, setInfo] = useState<AppInfo | null>(null);
  const [health, setHealth] = useState<SystemHealth | null>(null);
  const [healthBusy, setHealthBusy] = useState(false);
  const [metrics, setMetrics] = useState<RuntimeMetrics | null>(null);
  /** 界面缩放：本机偏好，写入 localStorage，不随配置保存。 */
  const [zoom, setZoom] = useState<ZoomLevel>(() => loadZoom());

  const changeZoom = (next: ZoomLevel) => {
    setZoom(next);
    applyZoom(next);
  };

  const refreshHealth = async () => {
    setHealthBusy(true);
    try {
      setHealth(await api.systemHealth());
    } catch (e) {
      setError(errorText(e));
    } finally {
      setHealthBusy(false);
    }
  };

  useEffect(() => {
    void api
      .loadConfig()
      .then(setConfig)
      .catch((e) => setError(errorText(e)));
    void api.appInfo().then(setInfo).catch(() => undefined);
    void api.systemHealth().then(setHealth).catch(() => undefined);
  }, []);

  // 运行指标 10 秒轮询：计数器只增不减，轮询成本低。
  useEffect(() => {
    let alive = true;
    const load = () => {
      api
        .runtimeMetrics()
        .then((m) => {
          if (alive) setMetrics(m);
        })
        .catch(() => undefined);
    };
    load();
    const timer = window.setInterval(load, 10_000);
    return () => {
      alive = false;
      window.clearInterval(timer);
    };
  }, []);

  const levelText: Record<string, string> = { ok: "正常", warn: "警告", error: "错误" };

  // 界面缩放属于本机显示偏好：立即生效并本地保存，不参与「保存配置」。
  const zoomCard = (
    <Card title="界面" subtitle="仅影响本机显示，修改立即生效">
      <div className="grid cols-4">
        <Field label="界面缩放" hint="按浏览器缩放的方式整体放大/缩小">
          <select
            value={zoom}
            onChange={(e) => changeZoom(Number(e.target.value) as ZoomLevel)}
          >
            {ZOOM_STEPS.map((z) => (
              <option key={z} value={z}>
                {Math.round(z * 100)}%
              </option>
            ))}
          </select>
        </Field>
      </div>
    </Card>
  );

  if (!config) {
    return (
      <>
        {zoomCard}
        <Card title="设置">
          <Empty text={error || "读取配置中…"} />
        </Card>
      </>
    );
  }

  const set = <K extends keyof AppConfig>(key: K, value: AppConfig[K]) =>
    setConfig({ ...config, [key]: value });

  const setRisk = (key: keyof AppConfig["risk"], value: number | boolean) =>
    setConfig({ ...config, risk: { ...config.risk, [key]: value } });

  const setMonitor = (key: keyof AppConfig["monitor"], value: number | boolean) =>
    setConfig({ ...config, monitor: { ...config.monitor, [key]: value } });

  const setNode = (index: number, patch: Partial<NodeConfig>) =>
    set(
      "nodes",
      config.nodes.map((n, i) => (i === index ? { ...n, ...patch } : n)),
    );

  const addNode = () =>
    set("nodes", [
      ...config.nodes,
      {
        id: "",
        endpoint: "",
        listen: "0.0.0.0:17701",
        token: "",
        egress_ip: null,
        enabled: true,
        disconnected_action: "block_open",
        tls: false,
        tls_dir: null,
      },
    ]);

  const removeNode = (index: number) =>
    set(
      "nodes",
      config.nodes.filter((_, i) => i !== index),
    );

  const save = async () => {
    if (
      config.risk.emergency_flatten_on.length > 0 &&
      !window.confirm(
        "自动减仓已开启：保证金或日内亏损熔断时会对全部持仓市价平仓。\n这是与「熔断只禁开仓」相反的行为，确认保存？",
      )
    ) {
      return;
    }
    setBusy(true);
    setError("");
    setMessage("");
    try {
      await api.saveConfig(config);
      setMessage("配置已写入 config/app.toml");
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <>
      <div className="page-head">
        <div>
          <h1>系统设置</h1>
          <p>资金、滑点与风控会作为回测/交易的默认值；CTP 密码建议用环境变量注入。</p>
        </div>
        <button className="primary" onClick={() => void save()} disabled={busy}>
          {busy ? "保存中…" : "保存配置"}
        </button>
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

      {zoomCard}

      <Card title="基础">
        <div className="grid cols-4">
          <Field label="初始资金" hint="元">
            <input
              type="number"
              value={config.initial_balance}
              onChange={(e) => set("initial_balance", Number(e.target.value))}
            />
          </Field>
          <Field label="滑点" hint="tick">
            <input
              type="number"
              value={config.slippage_ticks}
              onChange={(e) => set("slippage_ticks", Number(e.target.value))}
            />
          </Field>
          <Field label="默认合约">
            <input
              value={config.default_instrument}
              onChange={(e) => set("default_instrument", e.target.value)}
            />
          </Field>
          <Field label="默认周期">
            <input value={config.default_period} onChange={(e) => set("default_period", e.target.value)} />
          </Field>
        </div>
        <div className="grid cols-2" style={{ marginTop: "0.96rem" }}>
          <Field label="数据目录" hint="可空，相对工作区根目录">
            <input
              value={config.data_dir ?? ""}
              placeholder="data"
              onChange={(e) => set("data_dir", e.target.value || null)}
            />
          </Field>
          <Field label="记录实时 tick" hint="实时行情逐笔落盘到 <数据目录>/ticks">
            <select
              value={config.record_ticks ? "true" : "false"}
              onChange={(e) => set("record_ticks", e.target.value === "true")}
            >
              <option value="true">开启</option>
              <option value="false">关闭</option>
            </select>
          </Field>
        </div>
      </Card>

      <Card title="风控阈值" subtitle="回测默认不校验时段（enforce_sessions=false）">
        <div className="grid cols-4">
          <Field label="单笔最大手数">
            <input
              type="number"
              value={config.risk.max_order_qty}
              onChange={(e) => setRisk("max_order_qty", Number(e.target.value))}
            />
          </Field>
          <Field label="净持仓上限">
            <input
              type="number"
              value={config.risk.max_position_qty}
              onChange={(e) => setRisk("max_position_qty", Number(e.target.value))}
            />
          </Field>
          <Field label="单日最大亏损" hint="元">
            <input
              type="number"
              value={config.risk.max_daily_loss}
              onChange={(e) => setRisk("max_daily_loss", Number(e.target.value))}
            />
          </Field>
          <Field label="单日报单上限">
            <input
              type="number"
              value={config.risk.max_orders_per_day}
              onChange={(e) => setRisk("max_orders_per_day", Number(e.target.value))}
            />
          </Field>
          <Field label="单日撤单上限">
            <input
              type="number"
              value={config.risk.max_cancels_per_day}
              onChange={(e) => setRisk("max_cancels_per_day", Number(e.target.value))}
            />
          </Field>
          <Field label="单日报撤合计上限" hint="报单 + 撤单合计；0 关闭">
            <input
              type="number"
              value={config.risk.max_requests_per_day}
              onChange={(e) => setRisk("max_requests_per_day", Number(e.target.value))}
            />
          </Field>
          <Field label="合计预警比例" hint="0~1，达到配额该比例时预警；0 关闭">
            <input
              type="number"
              step="0.05"
              value={config.risk.total_warn_pct}
              onChange={(e) => setRisk("total_warn_pct", Number(e.target.value))}
            />
          </Field>
          <Field label="报单预警比例" hint="0~1，达到配额该比例时预警；0 关闭">
            <input
              type="number"
              step="0.05"
              value={config.risk.order_warn_pct}
              onChange={(e) => setRisk("order_warn_pct", Number(e.target.value))}
            />
          </Field>
          <Field label="撤单预警比例" hint="0~1，达到配额该比例时预警；0 关闭">
            <input
              type="number"
              step="0.05"
              value={config.risk.cancel_warn_pct}
              onChange={(e) => setRisk("cancel_warn_pct", Number(e.target.value))}
            />
          </Field>
          <Field label="重复报单窗口" hint="秒，窗口内完全相同的指令计为重复；0 关闭">
            <input
              type="number"
              value={config.risk.dup_window_secs}
              onChange={(e) => setRisk("dup_window_secs", Number(e.target.value))}
            />
          </Field>
          <Field label="每秒报单上限" hint="≤0 关闭">
            <input
              type="number"
              value={config.risk.max_orders_per_sec}
              onChange={(e) => setRisk("max_orders_per_sec", Number(e.target.value))}
            />
          </Field>
          <Field label="每秒撤单上限" hint="≤0 关闭">
            <input
              type="number"
              value={config.risk.max_cancels_per_sec}
              onChange={(e) => setRisk("max_cancels_per_sec", Number(e.target.value))}
            />
          </Field>
          <Field label="限价偏离上限" hint="比例">
            <input
              type="number"
              step="0.005"
              value={config.risk.max_price_deviation_pct}
              onChange={(e) => setRisk("max_price_deviation_pct", Number(e.target.value))}
            />
          </Field>
          <Field label="校验交易时段">
            <select
              value={config.risk.enforce_sessions ? "true" : "false"}
              onChange={(e) => setRisk("enforce_sessions", e.target.value === "true")}
            >
              <option value="true">开启</option>
              <option value="false">关闭</option>
            </select>
          </Field>
          <Field label="自动减仓" hint="命中熔断时市价平掉全部持仓；默认关闭">
            <select
              value={config.risk.emergency_flatten_on.join(",")}
              onChange={(e) =>
                setConfig({
                  ...config,
                  risk: {
                    ...config.risk,
                    emergency_flatten_on:
                      e.target.value === "" ? [] : e.target.value.split(","),
                  },
                })
              }
            >
              <option value="">关闭（默认）</option>
              <option value="margin">保证金熔断时</option>
              <option value="daily_loss">日内亏损熔断时</option>
              <option value="margin,daily_loss">两种熔断都触发</option>
            </select>
          </Field>
        </div>
      </Card>

      <Card
        title="实时监控阈值"
        subtitle="独立于下单校验：只要会话在跑就周期评估，危险级可停止开仓；比例类填 0~1"
      >
        <div className="grid cols-4">
          <Field label="监控开关" hint="关闭后不告警也不熔断">
            <select
              value={config.monitor.enabled ? "true" : "false"}
              onChange={(e) => setMonitor("enabled", e.target.value === "true")}
            >
              <option value="true">开启</option>
              <option value="false">关闭</option>
            </select>
          </Field>
          <Field label="保证金预警" hint="占用率比例，如 0.6">
            <input
              type="number"
              step="0.05"
              value={config.monitor.margin_usage_warn_pct}
              onChange={(e) => setMonitor("margin_usage_warn_pct", Number(e.target.value))}
            />
          </Field>
          <Field label="保证金危险" hint="触发后停止开仓">
            <input
              type="number"
              step="0.05"
              value={config.monitor.margin_usage_critical_pct}
              onChange={(e) => setMonitor("margin_usage_critical_pct", Number(e.target.value))}
            />
          </Field>
          <Field label="日内亏损预警" hint="相对单日最大亏损的比例">
            <input
              type="number"
              step="0.05"
              value={config.monitor.daily_loss_warn_pct}
              onChange={(e) => setMonitor("daily_loss_warn_pct", Number(e.target.value))}
            />
          </Field>
          <Field label="总敞口上限" hint="名义敞口/权益，≤0 关闭">
            <input
              type="number"
              step="0.5"
              value={config.monitor.max_gross_leverage}
              onChange={(e) => setMonitor("max_gross_leverage", Number(e.target.value))}
            />
          </Field>
          <Field label="单品种保证金占比" hint="≤0 关闭">
            <input
              type="number"
              step="0.05"
              value={config.monitor.max_product_margin_pct}
              onChange={(e) => setMonitor("max_product_margin_pct", Number(e.target.value))}
            />
          </Field>
          <Field label="单板块保证金占比" hint="≤0 关闭；板块来自 products.toml">
            <input
              type="number"
              step="0.05"
              value={config.monitor.max_sector_margin_pct}
              onChange={(e) => setMonitor("max_sector_margin_pct", Number(e.target.value))}
            />
          </Field>
          <Field label="告警冷却" hint="秒，同类型去重窗口">
            <input
              type="number"
              value={config.monitor.cooldown_secs}
              onChange={(e) => setMonitor("cooldown_secs", Number(e.target.value))}
            />
          </Field>
        </div>
      </Card>

      <Card
        title="交易节点"
        subtitle="一台机器跑一个 yixin-scope-node，一个进程一条独立公网出口；账户在「行情源管理」里归属节点"
        actions={
          <button className="ghost" onClick={addNode}>
            新增节点
          </button>
        }
      >
        <p className="muted small">
          改完保存后主控按新配置连节点；已在跑的会话需断开重连才切换。未归属节点的账户仍由主控本机直连柜台。
          节点进程用同一份配置启动：<code className="mono">yixin-scope-node --node-id &lt;id&gt;</code>。
        </p>
        {config.nodes.length === 0 ? (
          <Empty text="尚未配置交易节点" />
        ) : (
          config.nodes.map((n, i) => (
            <div key={i} style={{ marginTop: i === 0 ? "0.6rem" : "1rem" }}>
              <div className="row" style={{ justifyContent: "space-between" }}>
                <strong className="mono">{n.id || "未命名节点"}</strong>
                <button className="ghost" onClick={() => removeNode(i)}>
                  删除
                </button>
              </div>
              <div className="grid cols-4">
                <Field label="节点 id" hint="账户按它归属，需唯一">
                  <input value={n.id} onChange={(e) => setNode(i, { id: e.target.value })} />
                </Field>
                <Field label="主控连接地址" hint="host:port">
                  <input
                    value={n.endpoint}
                    placeholder="10.0.0.21:17701"
                    onChange={(e) => setNode(i, { endpoint: e.target.value })}
                  />
                </Field>
                <Field label="节点监听地址" hint="节点进程自己绑定">
                  <input
                    value={n.listen}
                    className="mono"
                    onChange={(e) => setNode(i, { listen: e.target.value })}
                  />
                </Field>
                <Field label="控制通道口令" hint="两端一致；空 = 不校验（仅限回环）">
                  <input value={n.token} onChange={(e) => setNode(i, { token: e.target.value })} />
                </Field>
                <Field label="公网出口 IP" hint="仅展示与审计用，可空">
                  <input
                    value={n.egress_ip ?? ""}
                    onChange={(e) => setNode(i, { egress_ip: e.target.value || null })}
                  />
                </Field>
                <Field label="启用">
                  <select
                    value={n.enabled ? "true" : "false"}
                    onChange={(e) => setNode(i, { enabled: e.target.value === "true" })}
                  >
                    <option value="true">启用</option>
                    <option value="false">停用</option>
                  </select>
                </Field>
                <Field label="主控失联后" hint="block_open：拒绝开仓并撤活动单（默认）">
                  <select
                    value={n.disconnected_action}
                    onChange={(e) => setNode(i, { disconnected_action: e.target.value })}
                  >
                    <option value="block_open">拒绝开仓并撤单</option>
                    <option value="halt">全部停止（halt）</option>
                  </select>
                </Field>
                <Field label="控制通道加密" hint="跨公网必须开启；两端证书同源">
                  <select
                    value={n.tls ? "true" : "false"}
                    onChange={(e) => setNode(i, { tls: e.target.value === "true" })}
                  >
                    <option value="false">明文（内网/回环）</option>
                    <option value="true">双向 TLS</option>
                  </select>
                </Field>
                <Field label="证书目录" hint={"留空用 <数据根>/config/tls"}>
                  <input
                    value={n.tls_dir ?? ""}
                    className="mono"
                    placeholder="config/tls"
                    onChange={(e) => setNode(i, { tls_dir: e.target.value || null })}
                  />
                </Field>
              </div>
            </div>
          ))
        )}
      </Card>

      <Card title="CTP 账户">
        <p className="muted small">
          CTP 账户与行情源请在页面右上角「行情源管理」中编辑，此处不再维护账户配置。
        </p>
      </Card>

      <Card
        title="系统自检"
        subtitle="配置/日历/数据目录可写/磁盘剩余/CTP 构建/网关与行情新鲜度"
        actions={
          <button className="ghost" disabled={healthBusy} onClick={() => void refreshHealth()}>
            {healthBusy ? "检查中…" : "刷新"}
          </button>
        }
      >
        {!health ? (
          <Empty text="尚未检查" />
        ) : (
          <>
            <p className="muted small">
              整体状态：{" "}
              <strong className={health.overall === "ok" ? "up" : health.overall === "warn" ? "warn" : "down"}>
                {levelText[health.overall] ?? health.overall}
              </strong>
            </p>
            <div className="table-wrap">
              <table>
                <thead>
                  <tr>
                    <th scope="col">检查项</th>
                    <th scope="col">状态</th>
                    <th scope="col">说明</th>
                  </tr>
                </thead>
                <tbody>
                  {health.checks.map((c) => (
                    <tr key={c.name}>
                      <td>{c.name}</td>
                      <td className={c.level === "ok" ? "up" : c.level === "warn" ? "warn" : "down"}>
                        {levelText[c.level] ?? c.level}
                      </td>
                      <td className="small">{c.detail}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          </>
        )}
      </Card>

      <Card title="运行指标" subtitle="引擎与行情线程的原子计数器，10 秒刷新；写盘均值为 Parquet 单次耗时">
        {!metrics ? (
          <Empty text="尚未采集" />
        ) : (
          <div className="grid cols-4">
            <Stat label="处理事件" value={metrics.events_processed.toLocaleString("zh-CN")} />
            <Stat label="行情 tick" value={metrics.md_ticks.toLocaleString("zh-CN")} />
            <Stat label="最大处理积压" value={`${metrics.loop_lag_ms_max} ms`} />
            <Stat label="风控拒绝" value={metrics.risk_rejects.toLocaleString("zh-CN")} />
            <Stat label="写盘次数" value={metrics.parquet_writes.toLocaleString("zh-CN")} />
            <Stat label="写盘均值" value={`${metrics.parquet_write_us_avg.toFixed(0)} µs`} />
            <Stat label="写盘最大" value={`${metrics.parquet_write_us_max} µs`} />
            <Stat label="算法子单" value={metrics.algo_children.toLocaleString("zh-CN")} />
          </div>
        )}
      </Card>

      {info && (
        <Card
          title="系统基本信息"
          subtitle="报送《程序化功能测试过程记录报告》封面字段（只读）"
        >
          <div className="table-wrap">
            <table>
              <tbody>
                <tr>
                  <th scope="col">系统名称</th>
                  <td className="mono">YiXinScope</td>
                  <th scope="col">版本号</th>
                  <td className="mono">{info.version}</td>
                </tr>
                <tr>
                  <th scope="col">包大小</th>
                  <td className="mono">{info.package_size_mb.toFixed(1)} MB</td>
                  <th scope="col">App 类型</th>
                  <td>{info.app_type}</td>
                </tr>
                <tr>
                  <th scope="col">AppID</th>
                  <td className="mono">{info.app_id || "-"}</td>
                  <th scope="col">柜台（经纪商代码）</th>
                  <td className="mono">{info.broker_id || "-"}</td>
                </tr>
                <tr>
                  <th scope="col">交易前置</th>
                  <td className="mono">{info.td_front || "-"}</td>
                  <th scope="col">CTP 构建</th>
                  <td>{info.ctp ? "已启用" : "未启用"}</td>
                </tr>
                <tr>
                  <th scope="col">数据根目录</th>
                  <td className="mono" colSpan={3}>
                    {info.root}
                  </td>
                </tr>
              </tbody>
            </table>
          </div>
          <p className="muted small">
            包大小取当前可执行文件，正式报送请以 release 安装包为准；AppID/柜台取当前启用的账户。
          </p>
        </Card>
      )}

      <Card
        title="日志与取证"
        subtitle="合规日志（风控拦截 / 告警 / 柜台错误 / 连接事件）查询与 CSV 导出"
      >
        <CompliancePanel />
      </Card>
    </>
  );
}
