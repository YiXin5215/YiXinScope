/** 展示层格式化：所有金额从「分」换算。 */

export const yuan = (cents: number | null | undefined): string => {
  if (cents === null || cents === undefined || !Number.isFinite(cents)) return "-";
  return (cents / 100).toLocaleString("zh-CN", {
    minimumFractionDigits: 2,
    maximumFractionDigits: 2,
  });
};

export const money = (cents: number | null | undefined): string => `${yuan(cents)} 元`;

export const num = (v: number | null | undefined, digits = 2): string =>
  v === null || v === undefined || !Number.isFinite(v) ? "-" : v.toFixed(digits);

export const pct = (v: number | null | undefined, digits = 2): string =>
  v === null || v === undefined || !Number.isFinite(v) ? "-" : `${v.toFixed(digits)}%`;

export const signed = (v: number | null | undefined, digits = 2): string => {
  if (v === null || v === undefined || !Number.isFinite(v)) return "-";
  return `${v > 0 ? "+" : ""}${v.toFixed(digits)}`;
};

/** 大额数字压缩展示：12,345,678 → 1234.57 万。 */
export const compact = (v: number | null | undefined, digits = 2): string => {
  if (v === null || v === undefined || !Number.isFinite(v)) return "-";
  const abs = Math.abs(v);
  if (abs >= 1e8) return `${(v / 1e8).toFixed(digits)} 亿`;
  if (abs >= 1e4) return `${(v / 1e4).toFixed(digits)} 万`;
  return v.toLocaleString("zh-CN");
};

export const errorText = (e: unknown): string => {
  if (typeof e === "string") return e;
  if (e instanceof Error) return e.message;
  return JSON.stringify(e);
};
