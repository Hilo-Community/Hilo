import type { CockpitChatTab, CockpitPersonaMode, InspectorTab } from "./stores/index.js";

export * from "./stores/index.js";
export * from "./agent/store.js";
export * from "./agent/panel.js";
export * from "./settings/index.js";
export { restoreCachedSession } from "./stores/session-cache.js";
export * from "./ui/stream-renderer.js";
export * from "./ui/virtualizer.js";
export * from "./cockpit/cockpit-dom.js";
export * from "./judge/index.js";
export * from "./onboarding/index.js";
export * from "./theme/index.js";

export interface CockpitShellState {
  readonly activePersona: CockpitPersonaMode;
  readonly activeInspectorTab: InspectorTab;
  readonly chats: readonly CockpitChatTab[];
}

export function createInitialCockpitShellState(): CockpitShellState {
  return {
    activePersona: "Develop",
    activeInspectorTab: "code-diff",
    chats: [],
  };
}
export * from "./stores/preferences/notification-preferences.js";
export { readUiZoom } from "./stores/preferences/ui-preferences.js";
export { matchesIgnored, readCodePreferences } from "./stores/preferences/code-preferences.js";
