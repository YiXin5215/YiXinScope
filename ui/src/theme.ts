import {
  applyStoredTheme as sharedApplyStoredTheme,
  applyTheme as sharedApplyTheme,
  useTheme as sharedUseTheme,
  type ThemeMetaColors,
  type ThemeMode,
} from "./shared/theme";

export type { ThemeMode, ThemeMetaColors } from "./shared/theme";

const META_COLORS: ThemeMetaColors = { dark: "#080c13", light: "#eef2f7" };

export function applyTheme(theme: ThemeMode) {
  return sharedApplyTheme(theme, META_COLORS);
}

export function applyStoredTheme() {
  return sharedApplyStoredTheme(META_COLORS);
}

export function useTheme() {
  return sharedUseTheme(META_COLORS);
}
