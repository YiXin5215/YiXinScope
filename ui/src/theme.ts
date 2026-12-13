import { useCallback, useEffect, useState } from "react";

/** 界面主题：深色适合长时间盯盘，浅色适合白天办公环境。 */
export type ThemeMode = "dark" | "light";

const THEME_KEY = "rt.theme";

const THEMES: readonly ThemeMode[] = ["dark", "light"];

function readChoice<T extends string>(key: string, allowed: readonly T[], fallback: T): T {
  try {
    const saved = localStorage.getItem(key);
    return allowed.includes(saved as T) ? (saved as T) : fallback;
  } catch {
    return fallback;
  }
}

/** 把主题写到 <html> 上，CSS 通过 data-theme 切换变量；涨跌配色固定为红涨绿跌。 */
export function applyTheme(theme: ThemeMode) {
  const root = document.documentElement;
  root.dataset.theme = theme;
  root.style.colorScheme = theme;
  const meta = document.querySelector('meta[name="theme-color"]');
  if (meta) meta.setAttribute("content", theme === "dark" ? "#080c13" : "#eef2f7");
}

/** 首屏渲染前调用，避免深浅色闪烁。 */
export function applyStoredTheme() {
  applyTheme(readChoice(THEME_KEY, THEMES, "dark"));
}

export function useTheme() {
  const [theme, setThemeState] = useState<ThemeMode>(() => readChoice(THEME_KEY, THEMES, "dark"));

  useEffect(() => {
    applyTheme(theme);
    try {
      localStorage.setItem(THEME_KEY, theme);
    } catch {
      // 隐私模式下写入失败不影响当前会话。
    }
  }, [theme]);

  const setTheme = useCallback((next: ThemeMode) => setThemeState(next), []);
  const toggleTheme = useCallback(
    () => setThemeState((cur) => (cur === "dark" ? "light" : "dark")),
    [],
  );

  return { theme, setTheme, toggleTheme };
}
