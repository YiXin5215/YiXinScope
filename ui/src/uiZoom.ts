import { getCurrentWebview } from "@tauri-apps/api/webview";

/** 界面缩放：整页等比放大/缩小，等价于浏览器缩放，但由程序内设置控制。 */
const ZOOM_KEY = "rt.zoom";

/** 可选档位；100% 为设计基准，其余按 10%~25% 步进。 */
export const ZOOM_STEPS = [0.8, 0.9, 1, 1.1, 1.25] as const;

export type ZoomLevel = (typeof ZOOM_STEPS)[number];

function isTauri(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

/** 读取本地保存的缩放档位；非法值回落到 100%。 */
export function loadZoom(): ZoomLevel {
  try {
    const saved = Number(localStorage.getItem(ZOOM_KEY));
    return ZOOM_STEPS.includes(saved as ZoomLevel) ? (saved as ZoomLevel) : 1;
  } catch {
    return 1;
  }
}

/**
 * 桌面端用 WebView 原生缩放：断点、图表画布与字体一起缩放，效果和浏览器 Ctrl+滚轮一致。
 * 浏览器调试环境没有该 API，退化为根字号系数 --ui-zoom（所有 rem 尺寸随之缩放）。
 */
function applyCssZoom(zoom: number): void {
  document.documentElement.style.setProperty("--ui-zoom", zoom.toFixed(3));
}

export function applyZoom(zoom: ZoomLevel): void {
  try {
    localStorage.setItem(ZOOM_KEY, String(zoom));
  } catch {
    // 隐私模式下写入失败不影响当前会话。
  }
  if (!isTauri()) {
    applyCssZoom(zoom);
    return;
  }
  // 原生缩放生效时根字号系数保持 1，避免与 --dpi-scale 叠加放大两次。
  document.documentElement.style.setProperty("--ui-zoom", "1");
  try {
    void getCurrentWebview()
      .setZoom(zoom)
      .catch(() => applyCssZoom(zoom));
  } catch {
    // 权限缺失或 WebView 尚未就绪时退化为 CSS 缩放。
    applyCssZoom(zoom);
  }
}

/** 首屏渲染前恢复缩放，避免加载后跳变。 */
export function applyStoredZoom(): void {
  applyZoom(loadZoom());
}
