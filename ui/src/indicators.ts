export * from "./shared/indicators.ts";

import {
  loadIndicatorSettingsForKey,
  saveIndicatorSettingsForKey,
  type IndicatorSettingsState,
} from "./shared/indicators.ts";

export const INDICATOR_SETTINGS_KEY = "yixintrader.indicatorSettings.v1";

export function loadIndicatorSettings(storage?: Storage | null) {
  return loadIndicatorSettingsForKey(INDICATOR_SETTINGS_KEY, storage);
}

export function saveIndicatorSettings(state: IndicatorSettingsState, storage?: Storage | null) {
  return saveIndicatorSettingsForKey(INDICATOR_SETTINGS_KEY, state, storage);
}
