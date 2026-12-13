import { baseApi } from "./api/base";
import { strategyApi } from "./api/strategy";
import { tradingApi } from "./api/trading";

/**
 * Tauri 命令封装：参数名与 Rust 端 `#[tauri::command]` 签名一致（camelCase 映射到 snake_case）。
 * 出错时 invoke 抛出字符串，调用方直接用 `String(e)` 展示。
 *
 * 按模块拆在 `api/` 下，这里聚合导出，调用面保持 `api.xxx()` 不变。
 */
export const api = {
  ...baseApi,
  ...strategyApi,
  ...tradingApi,
};

export * from "./api/events";
