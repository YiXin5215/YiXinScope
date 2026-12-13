import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";
import "./styles.css";
import { applyStoredTheme } from "./theme";
import { applyStoredZoom } from "./uiZoom";

/**
 * DPI 自适应：Windows 清单已声明 PerMonitorV2 感知，这里再把根字号与
 * devicePixelRatio 挂钩，rem 定义的字体/间距会在跨显示器、系统缩放变化时重算。
 * 缩放做阻尼处理，避免与系统缩放叠加后布局被放大两次。
 */
function dpiScale(dpr: number): number {
  return Math.min(1.25, Math.max(1, 1 + (dpr - 1) * 0.2));
}

function applyDpiScale(): void {
  const dpr = window.devicePixelRatio || 1;
  document.documentElement.style.setProperty("--dpi-scale", dpiScale(dpr).toFixed(3));
}

/** 监听当前 DPR 对应的分辨率查询：窗口拖到缩放比不同的显示器时触发。 */
let resolutionQuery: MediaQueryList | null = null;

function onResolutionChange(): void {
  applyDpiScale();
  watchResolution();
}

function watchResolution(): void {
  resolutionQuery?.removeEventListener("change", onResolutionChange);
  resolutionQuery = window.matchMedia(`(resolution: ${window.devicePixelRatio || 1}dppx)`);
  resolutionQuery.addEventListener("change", onResolutionChange);
}

applyDpiScale();
watchResolution();
window.addEventListener("resize", applyDpiScale);
applyStoredZoom();
// 首屏 HTML 里的内联脚本只负责防闪，这里再按同一份存储应用一次，
// 保证 data-theme 与 useTheme 的初始状态永远来自同一处，不会出现「存了暗色却开着亮色」。
applyStoredTheme();

// 单入口：index.html 直接挂载策略交易界面。
const root = document.getElementById("root") as HTMLElement;

ReactDOM.createRoot(root).render(
  <React.StrictMode>
    <App />
  </React.StrictMode>,
);
