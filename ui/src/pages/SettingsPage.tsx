import { CompliancePanel } from "../components/CompliancePanel";
import SharedSettingsPage, { type SettingsSlotCtx } from "../shared/pages/SettingsPage";
import type { NodeConfig } from "../types";
import { Card, Empty, Field } from "../ui";

/** 交易节点配置卡（Scope 专属）：一个节点进程一条独立公网出口。 */
function NodesCard({ config, set }: SettingsSlotCtx) {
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

  return (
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
  );
}

export default function SettingsPage() {
  return (
    <SharedSettingsPage
      title="系统设置"
      productName="YiXinScope"
      renderExtra={(ctx) => <NodesCard {...ctx} />}
      renderCompliance={() => (
        <CompliancePanel logHint="logs/compliance/<账户>/<YYYYMMDD>.jsonl；运行日志：logs/yixin-scope.log.*" />
      )}
    />
  );
}
