import { useEffect, useMemo, useState } from "react";

import { api } from "../api";
import { errorText } from "../format";
import type { DatasetDetail, InstrumentSpec } from "../types";
import { productOf } from "../watchlist";
import { useDataRevision } from "./useDataRevision";

/** 可回测周期全集：日线在前，符合默认习惯。 */
export const ALL_PERIODS = ["1d", "1w", "1M", "1m", "5m", "15m", "30m", "1h"];

/** 周期对应的落盘数据：周/月线由日线合成，分钟级由 1 分钟合成。 */
export function sourcePeriodOf(period: string): "1d" | "1m" {
  return period === "1d" || period === "1w" || period === "1M" ? "1d" : "1m";
}

/** 由已落盘的基础周期推导可回测周期：没有日线就只能选分钟级，反之亦然。 */
export function derivablePeriods(basePeriods: string[]): string[] {
  const set = new Set(basePeriods);
  const out = new Set<string>();
  if (set.has("1d")) ["1d", "1w", "1M"].forEach((p) => out.add(p));
  if (set.has("1m")) ["1m", "5m", "15m", "30m", "1h"].forEach((p) => out.add(p));
  return ALL_PERIODS.filter((p) => out.has(p));
}

export interface DataInstrument {
  /** 数据集里的合约代码：历史数据入口只用它发起回测/回放。 */
  id: string;
  /** 行情数据模块返回的合约名称。 */
  name: string;
  /** 该合约当前可回测的周期（含由基础周期合成的周期）。 */
  periods: string[];
  /** 已落盘 K 线总数，用于下拉提示。 */
  bars: number;
}

/**
 * 历史数据入口统一数据源：直接消费数据模块的数据集清单，
 * 只暴露确实有数据、可回测的合约与周期。
 */
export function useDatasets(instruments: InstrumentSpec[] = []) {
  const revision = useDataRevision();
  const [details, setDetails] = useState<DatasetDetail[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState("");

  useEffect(() => {
    let alive = true;
    setLoading(true);
    api
      .listDatasetInfos()
      .then((list) => {
        if (!alive) return;
        setDetails(list);
        setError("");
      })
      .catch((e) => {
        if (!alive) return;
        setError(errorText(e));
      })
      .finally(() => {
        if (alive) setLoading(false);
      });
    return () => {
      alive = false;
    };
  }, [revision]);

  const list = useMemo<DataInstrument[]>(() => {
    const specById = new Map(instruments.map((s) => [s.id, s]));
    const grouped = new Map<string, { periods: Set<string>; bars: number }>();
    for (const ds of details) {
      if (!ds.instrument) continue;
      const entry = grouped.get(ds.instrument) ?? { periods: new Set<string>(), bars: 0 };
      entry.periods.add(ds.period);
      entry.bars += ds.bars;
      grouped.set(ds.instrument, entry);
    }
    return [...grouped.entries()]
      .map(([id, value]) => {
        // 名称一律取行情数据模块的合约名称；精确规格缺失时回落到品种规格。
        const spec = specById.get(id) ?? specById.get(productOf(id));
        const stored = [...value.periods].sort(
          (a, b) => ALL_PERIODS.indexOf(a) - ALL_PERIODS.indexOf(b),
        );
        return {
          id,
          name: spec?.name ?? id,
          periods: derivablePeriods(stored),
          bars: value.bars,
        };
      })
      .sort((a, b) => a.id.localeCompare(b.id));
  }, [details, instruments]);

  return { instruments: list, loading, error };
}
