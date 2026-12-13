import { Fragment, useCallback, useEffect, useMemo, useState } from "react";
import { api } from "../api";
import { errorText } from "../format";
import { useDataRevision } from "../hooks/useDataRevision";
import type {
  ClearReport,
  ContractRow,
  DatasetDetail,
  DataResponse,
  DeleteReport,
  ExportReport,
  InstrumentSpec,
  QualityReport,
  StoreQualityReport,
  TickDayInfo,
} from "../types";
import { Card, Empty, ErrorBanner, Field } from "../ui";
import { periodLabel } from "../watchlist";

type SortKey = "dataset" | "bars" | "trading_days" | "first" | "last" | "missing_weekdays" | "bytes";

const dayOf = (dt: string | null): string => (dt ? dt.slice(0, 10) : "-");

/** 周期分组展示顺序：落盘周期在前，合成周期在后，未列出的按字典序排在末尾。 */
const PERIOD_ORDER = ["1d", "1m", "5m", "15m", "30m", "1h", "1w", "1M"];
const periodRank = (period: string): number => {
  const i = PERIOD_ORDER.indexOf(period);
  return i === -1 ? PERIOD_ORDER.length : i;
};

function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "-";
  const units = ["B", "KB", "MB", "GB", "TB"];
  let value = bytes;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit += 1;
  }
  return `${value.toFixed(unit === 0 ? 0 : 1)} ${units[unit]}`;
}

export default function DataPage({ instruments }: { instruments: InstrumentSpec[] }) {
  // 合约名称统一取行情数据模块的规格，避免各页自造展示名。
  const nameById = new Map(instruments.map((s) => [s.id, s.name]));
  const [instrument, setInstrument] = useState("SHFE.rb");
  const [period, setPeriod] = useState("1d");
  const [bars, setBars] = useState(500);
  const [start, setStart] = useState("2024-01-02");
  const [seed, setSeed] = useState(42);
  const [csvPath, setCsvPath] = useState("");
  const [onlSymbol, setOnlSymbol] = useState("SHFE.rb");
  const [onlSource, setOnlSource] = useState("sina_1d");
  const [onlStart, setOnlStart] = useState("");
  const [onlEnd, setOnlEnd] = useState("");
  const [contractExchange, setContractExchange] = useState("SHFE");
  const [contractProduct, setContractProduct] = useState("");
  const [contractRows, setContractRows] = useState<ContractRow[]>([]);
  const [contractsBusy, setContractsBusy] = useState(false);
  const [datasets, setDatasets] = useState<DatasetDetail[]>([]);
  const [tickDays, setTickDays] = useState<TickDayInfo[]>([]);
  const [query, setQuery] = useState("");
  const [sortKey, setSortKey] = useState<SortKey>("dataset");
  const [sortDir, setSortDir] = useState<1 | -1>(1);
  const [expanded, setExpanded] = useState("");
  // 按周期分组的折叠状态：未记录的周期默认展开。
  const [collapsedPeriods, setCollapsedPeriods] = useState<Record<string, boolean>>({});
  const [busy, setBusy] = useState(false);
  const [quality, setQuality] = useState<QualityReport | null>(null);
  const [qualityBusy, setQualityBusy] = useState("");
  const [storeReport, setStoreReport] = useState<StoreQualityReport | null>(null);
  const [storeBusy, setStoreBusy] = useState(false);
  const [updating, setUpdating] = useState("");
  const [batch, setBatch] = useState<{ done: number; total: number } | null>(null);
  const [clearScope, setClearScope] = useState<"all" | "bars" | "ticks">("all");
  const [clearPreview, setClearPreview] = useState<ClearReport | null>(null);
  const [clearing, setClearing] = useState("");
  const [notice, setNotice] = useState("");
  const [error, setError] = useState("");
  // 导入/删除/实时落盘都会推进修订号，页面据此自动重拉（含 tick 概览）。
  const dataRevision = useDataRevision();

  const refresh = useCallback(async () => {
    try {
      const [infos, ticks] = await Promise.all([api.listDatasetInfos(), api.tickOverview()]);
      setDatasets(infos);
      setTickDays(ticks);
    } catch (e) {
      setError(errorText(e));
    }
  }, []);

  useEffect(() => {
    void refresh();
  }, [refresh, dataRevision]);

  const sorted = useMemo(() => {
    const keyword = query.trim().toLowerCase();
    const rows = datasets.filter((ds) => ds.dataset.toLowerCase().includes(keyword));
    const valueOf = (ds: DatasetDetail): string | number => {
      switch (sortKey) {
        case "dataset":
          return ds.dataset;
        case "first":
          return ds.first ?? "";
        case "last":
          return ds.last ?? "";
        default:
          return ds[sortKey];
      }
    };
    rows.sort((a, b) => {
      const av = valueOf(a);
      const bv = valueOf(b);
      const order =
        typeof av === "number" && typeof bv === "number"
          ? av - bv
          : String(av).localeCompare(String(bv));
      return order * sortDir;
    });
    return rows;
  }, [datasets, query, sortKey, sortDir]);

  const totals = useMemo(
    () =>
      datasets.reduce(
        (acc, ds) => ({ bars: acc.bars + ds.bars, bytes: acc.bytes + ds.bytes }),
        { bars: 0, bytes: 0 },
      ),
    [datasets],
  );

  /** 搜索与排序后按周期分组，组内顺序沿用表格当前的排序结果。 */
  const periodGroups = useMemo(() => {
    const map = new Map<string, DatasetDetail[]>();
    for (const ds of sorted) {
      const rows = map.get(ds.period);
      if (rows) rows.push(ds);
      else map.set(ds.period, [ds]);
    }
    return [...map.entries()]
      .map(([period, rows]) => ({
        period,
        rows,
        bars: rows.reduce((sum, r) => sum + r.bars, 0),
        bytes: rows.reduce((sum, r) => sum + r.bytes, 0),
      }))
      .sort(
        (a, b) => periodRank(a.period) - periodRank(b.period) || a.period.localeCompare(b.period),
      );
  }, [sorted]);

  const tickSummary = useMemo(() => {
    const rows = [...tickDays].sort((a, b) =>
      a.day === b.day ? a.instrument.localeCompare(b.instrument) : b.day.localeCompare(a.day),
    );
    return {
      rows,
      days: new Set(tickDays.map((t) => t.day)).size,
      instruments: new Set(tickDays.map((t) => t.instrument)).size,
      ticks: tickDays.reduce((sum, t) => sum + t.ticks, 0),
      bytes: tickDays.reduce((sum, t) => sum + t.bytes, 0),
    };
  }, [tickDays]);

  const toggleSort = (key: SortKey) => {
    if (sortKey === key) {
      setSortDir((d) => (d === 1 ? -1 : 1));
    } else {
      setSortKey(key);
      setSortDir(1);
    }
  };

  const sortHead = (key: SortKey, label: string) => (
    <th scope="col">
      <button className="link" onClick={() => toggleSort(key)}>
        {label}
        {sortKey === key ? (sortDir === 1 ? " ↑" : " ↓") : ""}
      </button>
    </th>
  );

  const validateStoreAll = async () => {
    setStoreBusy(true);
    setError("");
    try {
      setStoreReport(await api.validateStoreAll());
    } catch (e) {
      setError(errorText(e));
    } finally {
      setStoreBusy(false);
    }
  };

  const checkQuality = async (ds: DatasetDetail) => {
    setQualityBusy(ds.dataset);
    setError("");
    try {
      setQuality(await api.checkQuality(ds.instrument, ds.period));
    } catch (e) {
      setError(errorText(e));
    } finally {
      setQualityBusy("");
    }
  };

  const updateFromSina = async (ds: DatasetDetail) => {
    setUpdating(ds.dataset);
    setError("");
    setNotice("");
    try {
      const r = await api.updateFromSina(ds.instrument, ds.period);
      const tail = r.last_after ? `最新 ${r.last_after}` : "暂无最新时间";
      setNotice(
        `${r.dataset}：${r.added > 0 ? `新增 ${r.added} 根` : "已是最新"}，${tail}` +
          (r.warning ? `。${r.warning}` : ""),
      );
      setQuality(null);
      await refresh();
    } catch (e) {
      setError(errorText(e));
    } finally {
      setUpdating("");
    }
  };

  /** 一键更新：串行遍历所有 1m/1d 数据集，用新浪行情补齐到最新，汇总结果。 */
  const updateAllFromSina = async () => {
    const targets = datasets.filter((ds) => ds.period === "1m" || ds.period === "1d");
    if (targets.length === 0) {
      setError("没有可更新的 1 分钟 / 日线数据集，请先导入数据");
      return;
    }
    setError("");
    setNotice("");
    setQuality(null);
    setBatch({ done: 0, total: targets.length });
    let addedTotal = 0;
    let failed = 0;
    let unchanged = 0;
    const details: string[] = [];
    try {
      for (let i = 0; i < targets.length; i++) {
        const ds = targets[i];
        setUpdating(ds.dataset);
        try {
          const r = await api.updateFromSina(ds.instrument, ds.period);
          addedTotal += r.added;
          if (r.added === 0 && !r.warning) unchanged++;
          if (r.added > 0 || r.warning) {
            details.push(
              `${r.dataset}：${r.added > 0 ? `新增 ${r.added} 根` : "已是最新"}${
                r.warning ? `；${r.warning}` : ""
              }`,
            );
          }
        } catch (e) {
          failed++;
          details.push(`${ds.dataset}：更新失败 — ${errorText(e)}`);
        }
        setBatch({ done: i + 1, total: targets.length });
      }
      setNotice(
        [
          `已处理 ${targets.length} 个数据集：新增 ${addedTotal} 根 K 线` +
            (unchanged > 0 ? `，${unchanged} 个已是最新` : "") +
            (failed > 0 ? `，失败 ${failed} 个` : ""),
          ...details,
        ].join("\n"),
      );
      await refresh();
    } finally {
      setUpdating("");
      setBatch(null);
    }
  };

  const run = async (fn: () => Promise<DataResponse>) => {
    setBusy(true);
    setError("");
    try {
      await fn();
      await refresh();
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };

  const runOnline = async () => {
    // 源后缀携带周期（sina_1d / *_1m），后端仅接受落盘周期 1m/1d。
    const period = onlSource.endsWith("1d") ? "1d" : "1m";
    const source = onlSource.slice(0, onlSource.lastIndexOf("_"));
    await run(() =>
      api.importHistory(onlSymbol.trim(), period, source, onlStart.trim(), onlEnd.trim()),
    );
  };

  const loadContracts = async () => {
    setContractsBusy(true);
    setError("");
    try {
      setContractRows(await api.listContracts(contractExchange, contractProduct.trim()));
    } catch (e) {
      setError(errorText(e));
    } finally {
      setContractsBusy(false);
    }
  };

  const afterMutation = async () => {
    setQuality(null);
    await refresh();
  };

  const previewClear = async () => {
    setClearing("preview");
    setError("");
    try {
      setClearPreview(await api.clearAllData(clearScope, true));
    } catch (e) {
      setError(errorText(e));
    } finally {
      setClearing("");
    }
  };

  const clearAll = async () => {
    const label =
      clearScope === "all"
        ? "全部行情数据（K 线 + Tick）"
        : clearScope === "bars"
          ? "全部 K 线数据"
          : "全部 Tick 数据";
    const tip = clearPreview
      ? `将永久删除${label}：${clearPreview.files} 个文件，约释放 ${formatBytes(
          clearPreview.bytes,
        )}，确定继续？`
      : `未预览影响，确认永久删除${label}？`;
    if (!window.confirm(tip)) return;
    setClearing("clear");
    setError("");
    setNotice("");
    try {
      const r = await api.clearAllData(clearScope, false);
      setClearPreview(r);
      setQuality(null);
      setNotice(`已清空${label}：删除 ${r.files} 个文件，释放 ${formatBytes(r.bytes)}`);
      await refresh();
    } catch (e) {
      setError(errorText(e));
    } finally {
      setClearing("");
    }
  };

  return (
    <>
      <div className="page-head">
        <div>
          <h1>数据中心</h1>
          <p>
            Parquet 日线存储：模拟数据用于打通链路，CSV / 在线源（新浪、东财）用于导入真实历史行情。
          </p>
        </div>
        <button className="ghost" onClick={() => void refresh()} disabled={busy}>
          刷新
        </button>
      </div>

      {error && <ErrorBanner message={error} onClose={() => setError("")} />}

      <div className="grid cols-2">
        <Card title="生成模拟日线" subtitle="确定性随机游走，便于回测与演示">
          <div className="grid cols-2">
            <Field label="合约">
              <select value={instrument} onChange={(e) => setInstrument(e.target.value)}>
                {instruments.map((s) => (
                  <option key={s.id} value={s.id}>
                    {s.id} · {s.name}
                  </option>
                ))}
              </select>
            </Field>
            <Field label="周期" hint="仅 1m/1d 落盘，其余周期在读取时合成">
              <select value={period} onChange={(e) => setPeriod(e.target.value)}>
                <option value="1d">日线 1d</option>
                <option value="1m">1 分钟 1m</option>
              </select>
            </Field>
            <Field label="K 线数量">
              <input
                type="number"
                min={1}
                value={bars}
                onChange={(e) => setBars(Number(e.target.value))}
              />
            </Field>
            <Field label="起始日期">
              <input value={start} onChange={(e) => setStart(e.target.value)} />
            </Field>
            <Field label="随机种子">
              <input
                type="number"
                value={seed}
                onChange={(e) => setSeed(Number(e.target.value))}
              />
            </Field>
          </div>
          <div className="hr" />
          <button
            className="primary"
            disabled={busy}
            onClick={() =>
              void run(() => api.generateMock(instrument, period, bars, start, seed))
            }
          >
            生成并写入
          </button>
        </Card>

        <Card title="导入 CSV" subtitle="列：date[,time],open,high,low,close,volume[,open_interest]">
          <div className="grid">
            <Field label="CSV 绝对路径">
              <input
                value={csvPath}
                placeholder="D:\\data\\rb_1d.csv"
                onChange={(e) => setCsvPath(e.target.value)}
              />
            </Field>
            <Field label="合约 / 周期">
              <div className="row gap">
                <input value={instrument} onChange={(e) => setInstrument(e.target.value)} />
                <select value={period} onChange={(e) => setPeriod(e.target.value)}>
                  <option value="1d">1d</option>
                  <option value="1m">1m</option>
                </select>
              </div>
            </Field>
          </div>
          <div className="hr" />
          <button
            className="ghost"
            disabled={busy || csvPath.trim().length === 0}
            onClick={() => void run(() => api.importCsv(instrument, period, csvPath.trim()))}
          >
            导入
          </button>
        </Card>
      </div>

      <div className="grid cols-2">
        <Card
          title="在线导入（免终端）"
          subtitle="新浪：日线全历史 + 分钟近几个交易日；东财：分钟近期补缺（网络受限时自动降级新浪）"
        >
          <div className="grid cols-2">
            <Field label="合约" hint="主力连续 SHFE.rb / 具体合约 SHFE.rb2601">
              <input
                value={onlSymbol}
                onChange={(e) => setOnlSymbol(e.target.value)}
              />
            </Field>
            <Field label="数据源">
              <select value={onlSource} onChange={(e) => setOnlSource(e.target.value)}>
                <option value="sina_1d">新浪 · 日线全历史</option>
                <option value="sina_1m">新浪 · 1分钟（近几日）</option>
                <option value="em_1m">东财 · 1分钟（近期补缺）</option>
                <option value="auto_1m">自动 · 1分钟（东财优先）</option>
              </select>
            </Field>
            <Field label="起始交易日" hint="可选，夜盘归属次一交易日">
              <input value={onlStart} onChange={(e) => setOnlStart(e.target.value)} />
            </Field>
            <Field label="结束交易日">
              <input value={onlEnd} onChange={(e) => setOnlEnd(e.target.value)} />
            </Field>
          </div>
          <div className="hr" />
          <button
            className="primary"
            disabled={busy || onlSymbol.trim().length === 0}
            onClick={() => void runOnline()}
          >
            拉取并入库
          </button>
        </Card>

        <Card
          title="合约清单（东财）"
          subtitle="用于主力连续展开：查看各交易所在市合约与中文名"
        >
          <div className="grid cols-2">
            <Field label="交易所">
              <select value={contractExchange} onChange={(e) => setContractExchange(e.target.value)}>
                {["SHFE", "DCE", "CZCE", "CFFEX", "INE", "GFEX"].map((ex) => (
                  <option key={ex} value={ex}>
                    {ex}
                  </option>
                ))}
              </select>
            </Field>
            <Field label="品种过滤" hint="如 rb，留空显示全部">
              <input
                value={contractProduct}
                onChange={(e) => setContractProduct(e.target.value)}
              />
            </Field>
          </div>
          <div className="hr" />
          <button
            className="ghost"
            disabled={contractsBusy}
            onClick={() => void loadContracts()}
          >
            {contractsBusy ? "查询中…" : "查询合约"}
          </button>
          {contractRows.length > 0 && (
            <>
              <div className="hr" />
              <div className="scroll" style={{ maxHeight: "17.6rem" }}>
                <table>
                  <thead>
                    <tr>
                      <th scope="col">合约</th>
                      <th scope="col">名称</th>
                      <th scope="col">交易所</th>
                    </tr>
                  </thead>
                  <tbody>
                    {contractRows.slice(0, 200).map((r) => (
                      <tr key={r.code}>
                        <td>{r.code}</td>
                        <td>{r.name}</td>
                        <td>{r.exchange}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
              {contractRows.length > 200 && (
                <p className="muted">共 {contractRows.length} 条，仅显示前 200 条。</p>
              )}
            </>
          )}
        </Card>
      </div>

      <Card
        title="实时 Tick 采集"
        subtitle="CTP 行情订阅期间逐笔落盘到 data/ticks/<交易日>/<合约>.parquet；500ms 攒批、停录后合并小文件，可在设置页关闭"
      >
        {tickSummary.rows.length === 0 ? (
          <Empty text="暂无 tick 数据：连接行情或启动模拟盘后自动开始采集" />
        ) : (
          <>
            <p className="muted small">
              {tickSummary.days} 个交易日 · {tickSummary.instruments} 个合约 ·{" "}
              {tickSummary.ticks.toLocaleString("zh-CN")} 笔 tick · 占用{" "}
              {formatBytes(tickSummary.bytes)}
            </p>
            <div className="scroll" style={{ maxHeight: "17.6rem" }}>
              <table>
                <thead>
                  <tr>
                    <th scope="col">交易日</th>
                    <th scope="col">合约</th>
                    <th scope="col">tick 数</th>
                    <th scope="col">文件</th>
                    <th scope="col">占用</th>
                  </tr>
                </thead>
                <tbody>
                  {tickSummary.rows.slice(0, 50).map((row) => (
                    <tr key={`${row.day}/${row.instrument}`}>
                      <td>{row.day}</td>
                      <td>
                        <span className="mono">{row.instrument}</span>
                        {nameById.get(row.instrument) && (
                          <span className="muted small"> · {nameById.get(row.instrument)}</span>
                        )}
                      </td>
                      <td>{row.ticks.toLocaleString("zh-CN")}</td>
                      <td>{row.files}</td>
                      <td>{formatBytes(row.bytes)}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
            {tickSummary.rows.length > 50 && (
              <p className="muted small">
                共 {tickSummary.rows.length} 行，仅显示最近 50 行。
              </p>
            )}
          </>
        )}
      </Card>

      <Card
        title="已有数据集"
        subtitle="data/bars/<合约>/<周期>/<年份>.parquet · 列表按周期分组，组标题可折叠；1 分钟与日线数据集可用「更新」走新浪补齐到最新，「一键更新全部」批量补齐所有周期"
        actions={
          <div className="row gap">
            <input
              value={query}
              placeholder="搜索合约或周期"
              style={{ minWidth: "17.6rem" }}
              onChange={(e) => setQuery(e.target.value)}
            />
            <button
              className="primary"
              disabled={batch !== null || busy || updating !== ""}
              title="串行遍历所有 1m/1d 数据集，用新浪行情补齐到最新"
              onClick={() => void updateAllFromSina()}
            >
              {batch ? `更新中 ${batch.done}/${batch.total}…` : "一键更新全部"}
            </button>
          </div>
        }
      >
        {notice && (
          <div className="banner ok" role="status">
            <span style={{ whiteSpace: "pre-line" }}>{notice}</span>
            <button className="link" onClick={() => setNotice("")}>
              关闭
            </button>
          </div>
        )}

        {datasets.length === 0 ? (
          <Empty text="还没有数据，先生成一份模拟日线" />
        ) : (
          <>
            <p className="muted small">
              {datasets.length} 个数据集 · {periodGroups.length} 个周期 ·{" "}
              {totals.bars.toLocaleString("zh-CN")} 根 K 线 · 占用 {formatBytes(totals.bytes)}
              {query.trim() && ` · 匹配 ${sorted.length} 个`}
            </p>
            <div className="scroll">
              <table>
                <thead>
                  <tr>
                    {sortHead("dataset", "合约")}
                    {sortHead("bars", "K 线数")}
                    {sortHead("trading_days", "交易日")}
                    {sortHead("first", "起始")}
                    {sortHead("last", "结束")}
                    {sortHead("missing_weekdays", "缺失工作日")}
                    {sortHead("bytes", "占用")}
                    <th scope="col">操作</th>
                  </tr>
                </thead>
                <tbody>
                  {periodGroups.map((group) => {
                    const collapsed = collapsedPeriods[group.period] === true;
                    return (
                      <Fragment key={group.period}>
                        <tr className="group-row">
                          <td colSpan={8}>
                            <div className="row gap" style={{ alignItems: "center" }}>
                              <button
                                className="link group-toggle"
                                title={collapsed ? "展开该周期" : "折叠该周期"}
                                onClick={() =>
                                  setCollapsedPeriods((prev) => ({
                                    ...prev,
                                    [group.period]: !collapsed,
                                  }))
                                }
                              >
                                {collapsed ? "▸" : "▾"}
                              </button>
                              <strong>{periodLabel(group.period)}</strong>
                              <span className="mono muted small">{group.period}</span>
                              <span className="muted small">
                                {group.rows.length} 个数据集 ·{" "}
                                {group.bars.toLocaleString("zh-CN")} 根 K 线 · 占用{" "}
                                {formatBytes(group.bytes)}
                              </span>
                            </div>
                          </td>
                        </tr>
                        {!collapsed &&
                          group.rows.map((ds) => (
                            <Fragment key={ds.dataset}>
                              <tr>
                                <td title={ds.dataset}>
                                  <span className="mono">{ds.instrument}</span>
                                  {nameById.get(ds.instrument) && (
                                    <span className="muted small"> · {nameById.get(ds.instrument)}</span>
                                  )}
                                </td>
                                <td>{ds.bars.toLocaleString("zh-CN")}</td>
                                <td>{ds.trading_days}</td>
                                <td>{dayOf(ds.first)}</td>
                                <td>{dayOf(ds.last)}</td>
                                <td className={ds.missing_weekdays > 0 ? "down" : ""}>
                                  {ds.missing_weekdays}
                                </td>
                                <td>{formatBytes(ds.bytes)}</td>
                                <td>
                                  <div className="row gap">
                                    {(ds.period === "1m" || ds.period === "1d") && (
                                      <button
                                        className="link"
                                        disabled={updating === ds.dataset || batch !== null}
                                        title="用新浪行情补齐到最新，不覆盖已有历史"
                                        onClick={() => void updateFromSina(ds)}
                                      >
                                        {updating === ds.dataset ? "更新中…" : "更新"}
                                      </button>
                                    )}
                                    <button
                                      className="link"
                                      disabled={qualityBusy === ds.dataset}
                                      onClick={() => void checkQuality(ds)}
                                    >
                                      {qualityBusy === ds.dataset ? "检查中…" : "体检"}
                                    </button>
                                    <button
                                      className="link"
                                      onClick={() =>
                                        setExpanded((prev) =>
                                          prev === ds.dataset ? "" : ds.dataset,
                                        )
                                      }
                                    >
                                      {expanded === ds.dataset ? "收起" : "管理"}
                                    </button>
                                  </div>
                                </td>
                              </tr>
                              {expanded === ds.dataset && (
                                <tr>
                                  <td colSpan={8}>
                                    <DatasetPanel
                                      info={ds}
                                      onChanged={afterMutation}
                                      onError={setError}
                                    />
                                  </td>
                                </tr>
                              )}
                            </Fragment>
                          ))}
                      </Fragment>
                    );
                  })}
                  {sorted.length === 0 && (
                    <tr>
                      <td colSpan={8}>
                        <span className="muted small">没有匹配「{query.trim()}」的数据集</span>
                      </td>
                    </tr>
                  )}
                </tbody>
              </table>
            </div>
          </>
        )}

        {quality && (
          <>
            <div className="hr" />
            <div className="row" style={{ justifyContent: "space-between" }}>
              <h3 style={{ margin: 0 }}>
                质量报告 · <span className="mono">{quality.dataset}</span>
              </h3>
              <div className="row gap">
                <strong className={quality.ok ? "up" : "down"}>
                  {quality.ok ? "通过" : "存在错误"}
                </strong>
                <button className="link" onClick={() => setQuality(null)}>
                  关闭
                </button>
              </div>
            </div>
            <p className="muted small">
              {quality.rows} 行 / {quality.trading_days} 个交易日 ·{" "}
              {quality.issues.length} 项发现
            </p>
            {quality.issues.length === 0 ? (
              <p className="muted small">未发现问题：时间戳、价格关系、成交量与交易日覆盖均正常。</p>
            ) : (
              <div className="scroll" style={{ maxHeight: "25.6rem" }}>
                <table>
                  <thead>
                    <tr>
                      <th scope="col">级别</th>
                      <th scope="col">代码</th>
                      <th scope="col">数量</th>
                      <th scope="col">说明</th>
                    </tr>
                  </thead>
                  <tbody>
                    {quality.issues.map((it) => (
                      <tr key={it.code}>
                        <td className={it.severity === "error" ? "down" : ""}>
                          {it.severity === "error" ? "错误" : "警告"}
                        </td>
                        <td className="mono">{it.code}</td>
                        <td>{it.count}</td>
                        <td>{it.detail}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            )}
          </>
        )}
      </Card>

      <Card
        title="整库巡检"
        subtitle="逐个数据集跑质量校验：重复时间戳、OHLC 非法、涨跌停越界、成交量为零与缺失交易日；单个数据集损坏只跳过不中断"
        actions={
          <button className="primary" disabled={storeBusy} onClick={() => void validateStoreAll()}>
            {storeBusy ? "巡检中…" : "开始巡检"}
          </button>
        }
      >
        {!storeReport ? (
          <Empty text="点击「开始巡检」校验全部已落盘数据集" />
        ) : storeReport.items.length === 0 && storeReport.skipped === 0 ? (
          <Empty text="当前没有已落盘数据集，巡检结果为空" />
        ) : (
          <>
            <p className="muted small">
              已校验 {storeReport.checked} 个数据集 · 错误 {storeReport.errors} · 警告{" "}
              {storeReport.warnings} · 跳过 {storeReport.skipped}
            </p>
            <div className="scroll" style={{ maxHeight: "25.6rem" }}>
              <table>
                <thead>
                  <tr>
                    <th scope="col">数据集</th>
                    <th scope="col">根数</th>
                    <th scope="col">交易日</th>
                    <th scope="col">错误</th>
                    <th scope="col">警告</th>
                    <th scope="col">首条摘要</th>
                  </tr>
                </thead>
                <tbody>
                  {storeReport.items.map((item) => (
                    <tr key={item.dataset}>
                      <td className="mono">{item.dataset}</td>
                      <td>{item.bars.toLocaleString("zh-CN")}</td>
                      <td>{item.trading_days}</td>
                      <td className={item.errors > 0 ? "down" : ""}>{item.errors}</td>
                      <td className={item.warnings > 0 ? "warn" : ""}>{item.warnings}</td>
                      <td className="small">{item.first_issue ?? "—"}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          </>
        )}
      </Card>

      <Card
        title="清空数据"
        subtitle="删除 data/bars 与 data/ticks 下的全部行情文件，不可恢复；订单与持仓记录不受影响"
      >
        <div className="row gap" style={{ alignItems: "flex-end", flexWrap: "wrap" }}>
          <Field label="清理范围">
            <select
              value={clearScope}
              onChange={(e) => {
                setClearScope(e.target.value as "all" | "bars" | "ticks");
                setClearPreview(null);
              }}
            >
              <option value="all">全部行情（K 线 + Tick）</option>
              <option value="bars">仅 K 线（data/bars）</option>
              <option value="ticks">仅 Tick（data/ticks）</option>
            </select>
          </Field>
          <button
            className="ghost"
            disabled={clearing.length > 0}
            onClick={() => void previewClear()}
          >
            {clearing === "preview" ? "统计中…" : "预览影响"}
          </button>
          <button
            className="danger"
            disabled={clearing.length > 0 || (datasets.length === 0 && tickSummary.rows.length === 0)}
            onClick={() => void clearAll()}
          >
            {clearing === "clear" ? "清空中…" : "清空数据"}
          </button>
        </div>
        <p className="muted small">
          当前：{datasets.length} 个 K 线数据集（{totals.bars.toLocaleString("zh-CN")} 根 K 线、
          {formatBytes(totals.bytes)}）· {tickSummary.ticks.toLocaleString("zh-CN")} 笔 tick（
          {formatBytes(tickSummary.bytes)}）
        </p>
        {clearPreview && (
          <p className="muted small">
            {clearPreview.dry_run ? "将删除" : "已删除"} {clearPreview.datasets} 个数据集 /{" "}
            {clearPreview.files} 个文件，{clearPreview.dry_run ? "约释放" : "释放"}{" "}
            {formatBytes(clearPreview.bytes)}（{clearPreview.bars.toLocaleString("zh-CN")} 根 K 线、
            {clearPreview.tick_rows.toLocaleString("zh-CN")} 笔 tick）。
          </p>
        )}
        <p className="muted small">
          实时行情正在采集 tick 时无法清空（请先停止行情订阅）；删除后不可恢复，请先导出需要的数据。
        </p>
      </Card>
    </>
  );
}

/** 数据集管理面板：缺口统计、按区间删除、删除整个数据集。 */
function DatasetPanel({
  info,
  onChanged,
  onError,
}: {
  info: DatasetDetail;
  onChanged: () => Promise<void>;
  onError: (message: string) => void;
}) {
  const [from, setFrom] = useState(dayOf(info.first) === "-" ? "" : dayOf(info.first));
  const [to, setTo] = useState(dayOf(info.last) === "-" ? "" : dayOf(info.last));
  const [preview, setPreview] = useState<DeleteReport | null>(null);
  const [busy, setBusy] = useState("");
  const [expFormat, setExpFormat] = useState<"csv" | "parquet">("csv");
  const [expFrom, setExpFrom] = useState(dayOf(info.first) === "-" ? "" : dayOf(info.first));
  const [expTo, setExpTo] = useState(dayOf(info.last) === "-" ? "" : dayOf(info.last));
  const [expBusy, setExpBusy] = useState(false);
  const [expResult, setExpResult] = useState<ExportReport | null>(null);

  const previewDelete = async () => {
    setBusy("preview");
    setPreview(null);
    try {
      setPreview(await api.deleteDatasetRange(info.instrument, info.period, from, to, true));
    } catch (e) {
      onError(errorText(e));
    } finally {
      setBusy("");
    }
  };

  const applyDelete = async () => {
    if (preview && preview.bars_removed === 0) {
      onError("所选区间没有可删除的数据");
      return;
    }
    const tip = preview
      ? `将删除 ${preview.bars_removed} 根 K 线（约释放 ${formatBytes(preview.bytes_freed)}），确定继续？`
      : `未预览影响，直接删除 ${from || "最早"} ~ ${to || "最新"} 的数据，确定继续？`;
    if (!window.confirm(tip)) return;
    setBusy("delete");
    try {
      await api.deleteDatasetRange(info.instrument, info.period, from, to, false);
      setPreview(null);
      await onChanged();
    } catch (e) {
      onError(errorText(e));
    } finally {
      setBusy("");
    }
  };

  const removeAll = async () => {
    if (
      !window.confirm(
        `确认删除整个数据集 ${info.dataset}？\n${info.bars} 根 K 线 / ${formatBytes(
          info.bytes,
        )}，删除后不可恢复。`,
      )
    ) {
      return;
    }
    setBusy("all");
    try {
      await api.deleteDataset(info.instrument, info.period);
      await onChanged();
    } catch (e) {
      onError(errorText(e));
    } finally {
      setBusy("");
    }
  };

  const doExport = async () => {
    setExpBusy(true);
    setExpResult(null);
    try {
      setExpResult(
        await api.exportDataset(info.instrument, info.period, expFormat, expFrom, expTo),
      );
    } catch (e) {
      onError(errorText(e));
    } finally {
      setExpBusy(false);
    }
  };

  return (
    <div className="grid">
      <div>
        <strong>缺口统计</strong>
        {info.gaps.length === 0 ? (
          <p className="muted small">区间内没有缺失的工作日。</p>
        ) : (
          <>
            <div className="scroll" style={{ maxHeight: "17.6rem" }}>
              <table>
                <thead>
                  <tr>
                    <th scope="col">缺失区间</th>
                    <th scope="col">工作日</th>
                  </tr>
                </thead>
                <tbody>
                  {info.gaps.map((gap) => (
                    <tr key={`${gap.from}~${gap.to}`}>
                      <td className="mono">
                        {gap.from} ~ {gap.to}
                      </td>
                      <td>{gap.days}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
            <p className="muted small">
              缺失按工作日统计，未扣除节假日；节假日区间补齐后通常仍会保持空缺。
            </p>
          </>
        )}
      </div>

      <div>
        <strong>按区间删除</strong>
        <div className="row gap" style={{ alignItems: "flex-end", flexWrap: "wrap" }}>
          <Field label="起始日期">
            <input
              value={from}
              placeholder="YYYY-MM-DD"
              onChange={(e) => setFrom(e.target.value)}
            />
          </Field>
          <Field label="结束日期">
            <input
              value={to}
              placeholder="YYYY-MM-DD"
              onChange={(e) => setTo(e.target.value)}
            />
          </Field>
          <button className="ghost" disabled={busy.length > 0} onClick={() => void previewDelete()}>
            {busy === "preview" ? "统计中…" : "预览影响"}
          </button>
          <button className="ghost" disabled={busy.length > 0} onClick={() => void applyDelete()}>
            {busy === "delete" ? "删除中…" : "删除区间"}
          </button>
        </div>
        {preview && (
          <p className="muted small">
            将删除 {preview.bars_removed} 根 K 线，移除 {preview.files_removed} 个年度文件、重写{" "}
            {preview.files_rewritten} 个，约释放 {formatBytes(preview.bytes_freed)}。
          </p>
        )}
        <p className="muted small">
          留空表示不限制该端；删除后年份文件会按剩余数据重写。
        </p>
      </div>

      <div>
        <strong>导出数据</strong>
        <div className="row gap" style={{ alignItems: "flex-end", flexWrap: "wrap" }}>
          <Field label="格式">
            <select
              value={expFormat}
              onChange={(e) => setExpFormat(e.target.value as "csv" | "parquet")}
            >
              <option value="csv">CSV（Excel 可开）</option>
              <option value="parquet">Parquet（无损）</option>
            </select>
          </Field>
          <Field label="起始日期">
            <input
              value={expFrom}
              placeholder="YYYY-MM-DD"
              onChange={(e) => setExpFrom(e.target.value)}
            />
          </Field>
          <Field label="结束日期">
            <input
              value={expTo}
              placeholder="YYYY-MM-DD"
              onChange={(e) => setExpTo(e.target.value)}
            />
          </Field>
          <button className="ghost" disabled={expBusy} onClick={() => void doExport()}>
            {expBusy ? "导出中…" : "导出"}
          </button>
        </div>
        {expResult && (
          <p className="muted small">
            已导出 {expResult.bars.toLocaleString("zh-CN")} 根 K 线（
            {formatBytes(expResult.bytes)}）到{" "}
            <span className="mono">{expResult.path}</span>
            <button className="link" onClick={() => setExpResult(null)}>
              隐藏
            </button>
          </p>
        )}
        <p className="muted small">
          留空表示不限制区间；支持 1m/1d 及合成周期（5m/15m/1h/1w/1M），文件默认写入
          output/export/，CSV 可直接再导入。
        </p>
      </div>

      <div className="row" style={{ justifyContent: "flex-end" }}>
        <button className="ghost" disabled={busy.length > 0} onClick={() => void removeAll()}>
          {busy === "all" ? "删除中…" : "删除整个数据集"}
        </button>
      </div>
    </div>
  );
}
