import { useMemo } from "react";
import { money, num, pct } from "../../format";
import type {
  InstrumentSpec,
  LiveSnapshot,
  MonitorLimits,
  RiskLimits,
} from "../../types";
import { Empty } from "../../ui";

/**
 * 实时风险仪表：把 `yixin_scope_risk::monitor` 的四条判据（保证金占用率 / 日内亏损 /
 * 总名义敞口 / 品种集中度）画成「当前值 vs 阈值」对照条。
 *
 * 口径与后端保持一致：分子分母全部取引擎账本（`LiveSnapshot`），不换用柜台报送
 * 的资金口径——否则会出现「仪表显示安全、引擎却已熔断」的两套说法。
 */

/** 一条风险指标：当前值、阈值刻度与展示口径。 */
interface Meter {
  key: string;
  label: string;
  /** 当前值展示文本。 */
  value: string;
  /** 与 warn/critical 同刻度的比值；null 表示数据不足，不画进度。 */
  ratio: number | null;
  warn: number | null;
  critical: number | null;
  unit: "pct" | "x";
  hint: string;
}

/** 合约的品种代码：与 Rust `InstrumentId::product()` 同口径（取开头连续字母）。 */
function productOf(code: string): string {
  const symbol = code.includes(".") ? code.slice(code.lastIndexOf(".") + 1) : code;
  const prefix = /^[A-Za-z]+/.exec(symbol);
  return prefix ? prefix[0] : symbol;
}

/** `last_prices` 存的是 tick 数，换回价格要乘合约的 tick_size。 */
function priceOf(ticks: number | undefined, tickSize: number | undefined): number | null {
  if (ticks === undefined || !tickSize || !Number.isFinite(ticks)) return null;
  return ticks * tickSize;
}

const toneOf = (m: Meter): "ok" | "warn" | "danger" => {
  if (m.ratio === null) return "ok";
  if (m.critical !== null && m.ratio >= m.critical) return "danger";
  if (m.warn !== null && m.ratio >= m.warn) return "warn";
  return "ok";
};

/** 进度条满格取「阈值与当前值中最大者」再留一成余量，阈值标记位置才稳定。 */
const scaleOf = (m: Meter): number => {
  const top = Math.max(m.ratio ?? 0, m.warn ?? 0, m.critical ?? 0);
  return top > 0 ? top * 1.12 : 1;
};

const tickText = (m: Meter, v: number): string =>
  m.unit === "pct" ? pct(v * 100, 0) : `${num(v, 1)}×`;

function RiskMeter({ meter }: { meter: Meter }) {
  const tone = toneOf(meter);
  const scale = scaleOf(meter);
  const width = meter.ratio === null ? 0 : Math.min(100, (meter.ratio / scale) * 100);
  const marks = [
    { v: meter.warn, cls: "warn" as const },
    { v: meter.critical, cls: "critical" as const },
  ].filter((m) => m.v !== null && m.v > 0);

  return (
    <div className={`risk-meter ${tone}`} title={meter.hint}>
      <div className="risk-meter-head">
        <span className="risk-meter-label">{meter.label}</span>
        <span className="risk-meter-value mono">{meter.value}</span>
      </div>
      <div className="risk-meter-track">
        <span className="risk-meter-fill" style={{ width: `${width}%` }} />
        {marks.map((m) => (
          <span
            key={m.cls}
            className={`risk-meter-mark ${m.cls}`}
            style={{ left: `${Math.min(100, ((m.v as number) / scale) * 100)}%` }}
            title={`${m.cls === "warn" ? "预警线" : "危险线"} ${tickText(meter, m.v as number)}`}
          />
        ))}
      </div>
      <div className="risk-meter-foot">{meter.hint}</div>
    </div>
  );
}

export function RiskMeters({
  ledger,
  monitor,
  risk,
  instruments,
}: {
  /** 引擎账本快照：风控判据与熔断都基于这一份。 */
  ledger: LiveSnapshot | null;
  monitor: MonitorLimits | null;
  risk: RiskLimits | null;
  instruments: InstrumentSpec[];
}) {
  const specMap = useMemo(() => new Map(instruments.map((s) => [s.id, s])), [instruments]);

  const meters = useMemo<Meter[]>(() => {
    const positions = ledger?.positions ?? [];
    const lastPrices = ledger?.last_prices ?? {};
    const equity = ledger ? ledger.account.equity / 100 : 0;
    const margin = ledger ? ledger.account.margin / 100 : 0;

    // 保证金占用率：分子只取保证金，冻结（如期权买方权利金）不参与。
    const usage = ledger === null ? null : equity > 0 ? (margin > 0 ? margin / equity : 0) : null;

    // 日内亏损进度：分母取 risk.max_daily_loss，与 RiskMonitor 的预警判据同源；
    // 到 100% 即触发 RiskEngine 的熔断，所以危险线固定在 1。
    const dayPnl = ledger ? ledger.day_pnl / 100 : null;
    const dailyLimit = risk?.max_daily_loss ?? 0;
    const loss = dayPnl !== null && dayPnl < 0 ? -dayPnl : 0;
    const lossRatio = dailyLimit > 0 && dayPnl !== null ? loss / dailyLimit : null;

    // 总名义敞口：期权按标的期货名义价值计量（避免权利金低估卖方风险），
    // 缺规格或缺最新价的持仓跳过并计数，不拿成本价硬凑。
    let notional = 0;
    let skipped = 0;
    for (const p of positions) {
      const qty = p.today_qty + p.yesterday_qty;
      if (qty === 0) continue;
      const spec = specMap.get(p.instrument);
      if (!spec) {
        skipped += 1;
        continue;
      }
      const opt = spec.option;
      const unit = opt
        ? (priceOf(lastPrices[opt.underlying], specMap.get(opt.underlying)?.tick_size) ??
          opt.strike_price)
        : priceOf(lastPrices[p.instrument], spec.tick_size);
      if (unit === null) {
        skipped += 1;
        continue;
      }
      notional += unit * spec.multiplier * qty;
    }
    const leverage = ledger === null || equity <= 0 ? null : notional / equity;

    // 品种集中度：单一品种保证金占全部保证金之比，与后端同一分组口径。
    let totalMargin = 0;
    const byProduct = new Map<string, number>();
    for (const p of positions) {
      const m = Math.abs(p.margin);
      if (m <= 0) continue;
      totalMargin += m;
      const key = productOf(p.instrument);
      byProduct.set(key, (byProduct.get(key) ?? 0) + m);
    }
    let topProduct = "";
    let topMargin = 0;
    for (const [key, m] of byProduct) {
      if (m > topMargin) {
        topProduct = key;
        topMargin = m;
      }
    }
    const concentration = totalMargin > 0 ? topMargin / totalMargin : null;

    const warnUsage = monitor?.margin_usage_warn_pct ?? null;
    const critUsage = monitor?.margin_usage_critical_pct ?? null;
    const warnLoss = monitor?.daily_loss_warn_pct ?? null;
    const maxLev = monitor?.max_gross_leverage ?? 0;
    const maxConc = monitor?.max_product_margin_pct ?? 0;

    return [
      {
        key: "margin",
        label: "保证金占用率",
        value: usage === null ? "-" : pct(usage * 100, 1),
        ratio: usage,
        warn: warnUsage && warnUsage > 0 ? warnUsage : null,
        critical: critUsage && critUsage > 0 ? critUsage : null,
        unit: "pct",
        hint: !monitor
          ? "监控阈值未加载（配置未读取）"
          : `预警 ${pct((warnUsage ?? 0) * 100, 0)} · 危险 ${pct((critUsage ?? 0) * 100, 0)}（0% 表示未启用，危险线停开仓）`,
      },
      {
        key: "daily",
        label: "日内亏损进度",
        value: dayPnl === null ? "-" : `${money(loss)} / ${money(dailyLimit)}`,
        ratio: lossRatio,
        warn: warnLoss && warnLoss > 0 ? warnLoss : null,
        critical: dailyLimit > 0 ? 1 : null,
        unit: "pct",
        hint:
          dailyLimit > 0
            ? `上限 ${num(dailyLimit, 0)} 元，已用 ${lossRatio === null ? "-" : pct(lossRatio * 100, 1)}；到 100% 熔断`
            : "未配置单日最大亏损（risk.max_daily_loss = 0）",
      },
      {
        key: "leverage",
        label: "总名义敞口",
        value:
          leverage === null
            ? "-"
            : `${num(leverage, 2)}×${skipped > 0 ? `（${skipped} 腿缺价格）` : ""}`,
        ratio: leverage,
        warn: maxLev > 0 ? maxLev : null,
        // 后端只设一条门槛且按 warning 出警，仪表上也只画一条线。
        critical: null,
        unit: "x",
        hint:
          maxLev > 0
            ? `上限 ${num(maxLev, 1)}× 权益；名义价值 ${num(notional, 0)} 元`
            : "未启用总敞口上限（monitor.max_gross_leverage ≤ 0）",
      },
      {
        key: "concentration",
        label: `品种集中度${topProduct ? ` · ${topProduct}` : ""}`,
        value: concentration === null ? "-" : pct(concentration * 100, 1),
        ratio: concentration,
        warn: maxConc > 0 ? maxConc : null,
        critical: null,
        unit: "pct",
        hint:
          maxConc > 0
            ? `单品种保证金占比上限 ${pct(maxConc * 100, 0)}；总保证金 ${money(totalMargin)}`
            : "未启用品种集中度上限（monitor.max_product_margin_pct ≤ 0）",
      },
    ];
  }, [ledger, monitor, risk, specMap]);

  if (!ledger) {
    return <Empty text="交易会话未运行，暂无实时风险指标" />;
  }

  return (
    <>
      {monitor && !monitor.enabled && (
        <div className="banner">
          <span>实时风控监控已关闭（monitor.enabled = false），下列阈值只展示不生效。</span>
        </div>
      )}
      <div className="risk-meters">
        {meters.map((m) => (
          <RiskMeter key={m.key} meter={m} />
        ))}
      </div>
      <div className="risk-limits">
        <div>
          <span>实时监控</span>
          <b className="mono">{monitor ? (monitor.enabled ? "开启" : "关闭") : "-"}</b>
        </div>
        <div>
          <span>告警冷却</span>
          <b className="mono">{monitor ? `${monitor.cooldown_secs} 秒` : "-"}</b>
        </div>
        <div>
          <span>单笔 / 净持仓</span>
          <b className="mono">
            {risk ? `${risk.max_order_qty} / ${risk.max_position_qty} 手` : "-"}
          </b>
        </div>
        <div>
          <span>单日报单 / 撤单</span>
          <b className="mono">
            {risk ? `${risk.max_orders_per_day} / ${risk.max_cancels_per_day} 笔` : "-"}
          </b>
        </div>
        <div>
          <span>单日报撤合计</span>
          <b className="mono">
            {risk
              ? `${risk.max_requests_per_day > 0 ? risk.max_requests_per_day : "关"} 笔`
              : "-"}
          </b>
        </div>
        <div>
          <span>每秒报单 / 撤单</span>
          <b className="mono">
            {risk
              ? `${risk.max_orders_per_sec > 0 ? risk.max_orders_per_sec : "关"} / ${
                  risk.max_cancels_per_sec > 0 ? risk.max_cancels_per_sec : "关"
                } 笔`
              : "-"}
          </b>
        </div>
        <div>
          <span>限价偏离上限</span>
          <b className="mono">{risk ? pct(risk.max_price_deviation_pct * 100, 1) : "-"}</b>
        </div>
        <div>
          <span>交易时段校验</span>
          <b className="mono">{risk ? (risk.enforce_sessions ? "开启" : "关闭") : "-"}</b>
        </div>
        <div>
          <span>日内基准权益</span>
          <b className="mono">{ledger ? money(ledger.day_start_equity) : "-"}</b>
        </div>
      </div>
      <p className="muted small">
        阈值来自 config/app.toml 的 [monitor] 与 [risk] 段，修改后需重启会话生效；
        指标按引擎账本计算，与熔断判据同源。
      </p>
    </>
  );
}