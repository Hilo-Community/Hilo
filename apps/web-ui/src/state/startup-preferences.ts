import { browserStorage } from "./ui-preferences.js";

export const RESTORE_OPTIONS = ["Default", "Agent Window", "Last Used Windows"] as const;
export type WindowRestoration = (typeof RESTORE_OPTIONS)[number];

export interface StartupPreferences {
  readonly tips: boolean;
  readonly windowRestoration: WindowRestoration;
  readonly continueAgents: boolean;
}

export const STARTUP_KEY = "hilo.settings.startup.v1";
const DEFAULTS: StartupPreferences = {
  tips: true,
  windowRestoration: "Default",
  continueAgents: true,
};

/** Read fresh each time: the Settings window writes it from another document. */
export function readStartupPreferences(doc: Document): StartupPreferences {
  try {
    const data = JSON.parse(browserStorage(doc)?.getItem(STARTUP_KEY) ?? "null");
    return {
      tips: data?.tips !== false,
      windowRestoration:
        RESTORE_OPTIONS.find((o) => o === data?.windowRestoration) ?? DEFAULTS.windowRestoration,
      continueAgents: data?.continueAgents !== false,
    };
  } catch {
    return DEFAULTS;
  }
}

export function saveStartupPreferences(doc: Document, next: StartupPreferences): void {
  try {
    browserStorage(doc)?.setItem(STARTUP_KEY, JSON.stringify(next));
  } catch {
    /* The choice still applies while Settings stays open. */
  }
}
