import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

// 本目录（ui/）：HTML 入口的解析基准，ESM 下不能用 __dirname。
const here = dirname(fileURLToPath(import.meta.url));

// Tauri 会以固定端口 5173 加载 dev 页面，strictPort 避免端口漂移导致白屏。
export default defineConfig({
  plugins: [react()],
  clearScreen: false,
  server: {
    port: 5173,
    strictPort: true,
    // 首屏入口预热：dev 启动时先转译壳层与入口 HTML，
    // 第一次打开窗口不用再逐个发现并编译依赖，白屏时间更短。
    warmup: {
      clientFiles: ["index.html", "src/main.tsx", "src/App.tsx"],
    },
  },
  // 预构建体积大且不常变的依赖，缩短冷启动与首次打开页面的等待。
  optimizeDeps: {
    include: [
      "react",
      "react-dom",
      "react-dom/client",
      "@tauri-apps/api/core",
      "@tauri-apps/api/event",
    ],
  },
  build: {
    target: "chrome110",
    outDir: "dist",
    emptyOutDir: true,
    cssCodeSplit: true,
    chunkSizeWarningLimit: 800,
    // 桌面端只跑 WebView2（Chromium 110+），不需要 modulepreload 垫片，少一段内联脚本。
    modulePreload: { polyfill: false },
    // 不再为每个 chunk 计算 gzip 体积：打包更快，产物大小由 CI/手动核对。
    reportCompressedSize: false,
    // 4KB 以内的小资源（图标、字体片段）内联进产物，减少请求数。
    assetsInlineLimit: 4096,
    rollupOptions: {
      // 单入口：index.html。
      input: { main: resolve(here, "index.html") },
      output: {
        // 页面已按路由懒加载，这里再把框架与 Tauri API 拆成稳定长缓存块。
        manualChunks: {
          "react-vendor": ["react", "react-dom"],
          "tauri-api": ["@tauri-apps/api/core", "@tauri-apps/api/event"],
        },
      },
    },
  },
});
