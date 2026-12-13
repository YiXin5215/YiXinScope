import { useEffect, useMemo, useState } from "react";
import { api } from "../api";
import { errorText, pct } from "../format";
import type { CommissionRate, ProductView } from "../types";
import { Card, Empty, ErrorBanner, Field } from "../ui";

/** 编辑态：交易时段用逗号分隔的文本，保存时再拆成数组。 */
type Draft = Omit<ProductView, "session"> & { session: string };

const toDraft = (p: ProductView): Draft => ({ ...p, session: p.session.join(", ") });

const toView = (d: Draft): ProductView => ({
  ...d,
  code: d.code.trim(),
  name: d.name.trim(),
  session: d.session
    .split(/[,，;；\s]+/)
    .map((s) => s.trim())
    .filter(Boolean),
});

const isPerLot = (r: CommissionRate | null | undefined): r is { per_lot: number } =>
  typeof r === "object" && r !== null;

const rateValue = (r: CommissionRate | null | undefined): number =>
  r === null || r === undefined ? 0 : isPerLot(r) ? r.per_lot : r;

const rateText = (r: CommissionRate | null | undefined): string => {
  if (r === null || r === undefined) return "—";
  return isPerLot(r) ? `${r.per_lot} 元/手` : `${(r * 100).toLocaleString("zh-CN", { maximumFractionDigits: 6 })}%`;
};

const RATIO_STEP = "0.00001";

/** 开/平仓费率：可在「按金额比例」与「按手固定」之间切换。 */
function RateField({
  label,
  value,
  onChange,
}: {
  label: string;
  value: CommissionRate;
  onChange: (rate: CommissionRate) => void;
}) {
  const perLot = isPerLot(value);
  return (
    <Field label={label} hint={perLot ? "元/手" : "如 0.0001 = 万分之 1"}>
      <div className="rate-edit">
        <select
          value={perLot ? "per_lot" : "ratio"}
          onChange={(e) =>
            onChange(
              e.target.value === "per_lot" ? { per_lot: rateValue(value) } : rateValue(value),
            )
          }
        >
          <option value="ratio">按金额比例</option>
          <option value="per_lot">按手固定</option>
        </select>
        <input
          type="number"
          min="0"
          step={perLot ? "0.1" : RATIO_STEP}
          value={rateValue(value)}
          onChange={(e) => {
            const v = Number(e.target.value);
            onChange(perLot ? { per_lot: v } : v);
          }}
        />
      </div>
      <span className="muted small">{rateText(value)}</span>
    </Field>
  );
}

/** 平今费率：留空表示沿用平仓费率。 */
function CloseTodayRate({
  value,
  fallback,
  onChange,
}: {
  value: CommissionRate | null;
  fallback: CommissionRate;
  onChange: (rate: CommissionRate | null) => void;
}) {
  const active = value !== null;
  const shown = active ? value : fallback;
  return (
    <Field label="平今" hint={active ? "元/手 / 比例" : "默认同平仓"}>
      <div className="rate-edit">
        <select
          value={!active ? "none" : isPerLot(shown) ? "per_lot" : "ratio"}
          onChange={(e) => {
            if (e.target.value === "none") onChange(null);
            else if (e.target.value === "per_lot") onChange({ per_lot: rateValue(shown) });
            else onChange(rateValue(shown));
          }}
        >
          <option value="none">不单独设置</option>
          <option value="ratio">按金额比例</option>
          <option value="per_lot">按手固定</option>
        </select>
        <input
          type="number"
          min="0"
          disabled={!active}
          step={isPerLot(shown) ? "0.1" : RATIO_STEP}
          value={rateValue(shown)}
          onChange={(e) => {
            const v = Number(e.target.value);
            onChange(isPerLot(shown) ? { per_lot: v } : v);
          }}
        />
      </div>
      <span className="muted small">{active ? rateText(value) : "与平仓相同"}</span>
    </Field>
  );
}

export default function ProductPage() {
  const [products, setProducts] = useState<ProductView[]>([]);
  const [code, setCode] = useState("");
  const [draft, setDraft] = useState<Draft | null>(null);
  const [query, setQuery] = useState("");
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [message, setMessage] = useState("");

  const apply = (list: ProductView[], select?: string) => {
    setProducts(list);
    const next = list.find((p) => p.code === select) ?? list.find((p) => p.code === code) ?? list[0];
    setCode(next?.code ?? "");
    setDraft(next ? toDraft(next) : null);
  };

  useEffect(() => {
    void api
      .listProducts()
      .then((list) => apply(list))
      .catch((e) => setError(errorText(e)))
      .finally(() => setLoading(false));
    // 只在首次进入时加载；后续保存走 apply 刷新。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const filtered = useMemo(() => {
    const q = query.trim().toLowerCase();
    if (!q) return products;
    return products.filter((p) =>
      [p.code, p.name, p.category, p.exchange].some((v) => v.toLowerCase().includes(q)),
    );
  }, [products, query]);

  const patch = (p: Partial<Draft>) => setDraft((d) => (d ? { ...d, ...p } : d));

  const select = (p: ProductView) => {
    setCode(p.code);
    setDraft(toDraft(p));
    setMessage("");
  };

  const save = async () => {
    if (!draft) return;
    setBusy(true);
    setError("");
    setMessage("");
    try {
      const list = await api.saveProduct(toView(draft));
      apply(list, draft.code);
      setMessage(
        `${draft.code} 已保存：合约参数/费率写入 config/instruments.toml，基本面写入 config/products.toml`,
      );
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };

  const current = products.find((p) => p.code === code);

  return (
    <>
      <div className="page-head">
        <div>
          <h1>品种规格</h1>
          <p>
            维护品种基本面与交易费率。乘数、tick、保证金、手续费与交易时段会同步到该品种的全部具体合约；
            基本面只用于展示与选品。
          </p>
        </div>
        <button className="primary" onClick={() => void save()} disabled={busy || !draft}>
          {busy ? "保存中…" : "保存品种"}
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

      <div className="split">
        <Card
          title="品种"
          subtitle={`${filtered.length} / ${products.length} 个`}
        >
          <div className="watch-add">
            <input
              placeholder="搜索代码 / 名称 / 板块"
              value={query}
              onChange={(e) => setQuery(e.target.value)}
            />
          </div>
          {filtered.length === 0 ? (
            <Empty text={loading ? "读取品种信息…" : "没有匹配的品种"} />
          ) : (
            <div className="watch-list">
              {filtered.map((p) => (
                <button
                  key={p.code}
                  className={`watch-item ${p.code === code ? "active" : ""}`}
                  onClick={() => select(p)}
                >
                  <span>
                    <span className="watch-symbol mono">{p.code}</span>
                    <span className="watch-name"> {p.name || "未命名"}</span>
                  </span>
                  <span className="watch-price mono small muted">{pct(p.margin_rate * 100)}</span>
                </button>
              ))}
            </div>
          )}
        </Card>

        {draft ? (
          <div>
            <Card
              title={`${draft.code} · ${draft.name || "未命名"}`}
              subtitle={`${draft.exchange}${draft.category ? ` · ${draft.category}` : ""}`}
            >
              <div className="grid cols-4">
                <Field label="品种代码" hint="不可修改">
                  <input value={draft.code} disabled />
                </Field>
                <Field label="品种名称">
                  <input value={draft.name} onChange={(e) => patch({ name: e.target.value })} />
                </Field>
                <Field label="交易所" hint="由代码推断">
                  <input value={draft.exchange} disabled />
                </Field>
                <Field label="板块">
                  <input
                    value={draft.category}
                    placeholder="黑色系 / 有色金属…"
                    onChange={(e) => patch({ category: e.target.value })}
                  />
                </Field>
                <Field label="报价单位">
                  <input
                    value={draft.quote_unit}
                    placeholder="元/吨"
                    onChange={(e) => patch({ quote_unit: e.target.value })}
                  />
                </Field>
                <Field label="合约乘数" hint="单位/手">
                  <input
                    type="number"
                    min="1"
                    value={draft.multiplier}
                    onChange={(e) => patch({ multiplier: Number(e.target.value) })}
                  />
                </Field>
                <Field label="最小变动价位" hint="tick">
                  <input
                    type="number"
                    min="0"
                    step="any"
                    value={draft.tick_size}
                    onChange={(e) => patch({ tick_size: Number(e.target.value) })}
                  />
                </Field>
                <Field label="保证金率" hint="0.12 = 12%">
                  <input
                    type="number"
                    min="0"
                    max="1"
                    step="0.01"
                    value={draft.margin_rate}
                    onChange={(e) => patch({ margin_rate: Number(e.target.value) })}
                  />
                </Field>
                <Field label="涨跌停板" hint="0.07 = 7%">
                  <input
                    type="number"
                    min="0"
                    max="1"
                    step="0.01"
                    value={draft.price_limit_pct}
                    onChange={(e) => patch({ price_limit_pct: Number(e.target.value) })}
                  />
                </Field>
              </div>
              <div className="grid cols-2" style={{ marginTop: "0.96rem" }}>
                <Field label="交易时段" hint="逗号分隔，跨零点如 21:00-02:30">
                  <input
                    value={draft.session}
                    placeholder="09:00-10:15, 10:30-11:30, 13:30-15:00"
                    onChange={(e) => patch({ session: e.target.value })}
                  />
                </Field>
              </div>
            </Card>

            <Card title="交易费率" subtitle="按金额比例时用名义价值计算；平今未设置则沿用平仓费率">
              <div className="grid cols-3">
                <RateField
                  label="开仓"
                  value={draft.commission_open}
                  onChange={(r) => patch({ commission_open: r })}
                />
                <RateField
                  label="平仓"
                  value={draft.commission_close}
                  onChange={(r) => patch({ commission_close: r })}
                />
                <CloseTodayRate
                  value={draft.commission_close_today}
                  fallback={draft.commission_close}
                  onChange={(r) => patch({ commission_close_today: r })}
                />
              </div>
            </Card>

            <Card title="基本面" subtitle="只保存在 config/products.toml，不参与撮合与风控">
              <div className="grid cols-3">
                <Field label="合约月份">
                  <input
                    value={draft.contract_months}
                    placeholder="1-12月"
                    onChange={(e) => patch({ contract_months: e.target.value })}
                  />
                </Field>
                <Field label="最后交易日">
                  <input
                    value={draft.last_trading_day}
                    placeholder="交割月第 15 个交易日"
                    onChange={(e) => patch({ last_trading_day: e.target.value })}
                  />
                </Field>
                <Field label="交割方式">
                  <input
                    value={draft.delivery}
                    placeholder="实物交割 / 现金交割"
                    onChange={(e) => patch({ delivery: e.target.value })}
                  />
                </Field>
              </div>
              <div className="grid" style={{ marginTop: "0.96rem" }}>
                <Field label="品种简介" hint="供需、季节性、相关品种、交割规则…">
                  <textarea
                    className="note"
                    value={draft.description}
                    onChange={(e) => patch({ description: e.target.value })}
                  />
                </Field>
              </div>
            </Card>
          </div>
        ) : (
          <Card title={current?.code ?? "品种信息"}>
            <Empty text={loading ? "读取品种信息…" : "请选择左侧品种"} />
          </Card>
        )}
      </div>
    </>
  );
}
