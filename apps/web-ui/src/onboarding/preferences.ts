import type { KeymapPresetId } from "@hilo/editor-cm6";
import { UiPreferences, browserStorage } from "../stores/preferences/ui-preferences.js";
import type {
  CardSurfaceTheme,
  OnboardingAgentId,
  OnboardingKeymapAppId,
  WelcomeLogoStageState,
} from "./welcome-stage.js";

export const ONBOARDING_PREFERENCES_KEY = "hilo.onboarding.preferences.v1";

export interface FirstRunOnboardingPreferences {
  readonly completed: boolean;
  readonly theme: CardSurfaceTheme;
  readonly keymap: KeymapPresetId;
  readonly keymapApp: OnboardingKeymapAppId | null;
  readonly enabledAgents: readonly OnboardingAgentId[];
}

const VALID_KEYMAPS: readonly KeymapPresetId[] = ["VsCode", "Vim", "JetBrains"];

const DEFAULTS: FirstRunOnboardingPreferences = {
  completed: false,
  theme: "dark",
  keymap: "VsCode",
  keymapApp: null,
  enabledAgents: [],
};

export function readOnboardingPreferences(doc: Document): FirstRunOnboardingPreferences {
  try {
    const raw = browserStorage(doc)?.getItem(ONBOARDING_PREFERENCES_KEY);
    if (!raw) return DEFAULTS;
    const parsed = JSON.parse(raw) as Partial<FirstRunOnboardingPreferences> | null;
    if (!parsed || typeof parsed !== "object") return DEFAULTS;
    const theme: CardSurfaceTheme = parsed.theme === "light" ? "light" : "dark";
    const keymap: KeymapPresetId =
      VALID_KEYMAPS.find((k) => k === parsed.keymap) ?? DEFAULTS.keymap;
    const keymapApp = typeof parsed.keymapApp === "string" ? parsed.keymapApp : null;
    const enabledAgents = Array.isArray(parsed.enabledAgents)
      ? parsed.enabledAgents.filter((id): id is OnboardingAgentId => typeof id === "string")
      : [];
    return {
      completed: parsed.completed === true,
      theme,
      keymap,
      keymapApp,
      enabledAgents,
    };
  } catch {
    return DEFAULTS;
  }
}

export function saveOnboardingPreferences(
  doc: Document,
  prefs: FirstRunOnboardingPreferences,
): void {
  try {
    browserStorage(doc)?.setItem(ONBOARDING_PREFERENCES_KEY, JSON.stringify(prefs));
  } catch {
    /* Storage can be unavailable in private sandboxes; choices still apply in memory. */
  }
}

/**
 * Commits all user choices from the Welcome Onboarding Stage into Hilo's real preference stores:
 * - Updates `UiPreferences` (`hilo.uiPreferences.v1`) so Dark / Light applies across all Hilo windows.
 * - Saves `FirstRunOnboardingPreferences` (`hilo.onboarding.preferences.v1`) with keymap & enabled ACPs.
 */
export function applyOnboardingStageChoices(
  doc: Document,
  state: WelcomeLogoStageState,
): FirstRunOnboardingPreferences {
  const uiPrefs = new UiPreferences(browserStorage(doc));
  uiPrefs.setTheme(state.cardSurface);

  const saved: FirstRunOnboardingPreferences = {
    completed: true,
    theme: state.cardSurface,
    keymap: state.keymap,
    keymapApp: state.keymapApp,
    enabledAgents: [...state.enabledAgents],
  };
  saveOnboardingPreferences(doc, saved);
  return saved;
}
