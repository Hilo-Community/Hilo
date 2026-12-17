import { browserStorage } from "./ui-preferences.js";

export const CURSOR_STYLES = ["Block", "Bar", "Underline"] as const;
export type CursorStyle = (typeof CURSOR_STYLES)[number];
export const TERMINAL_FONT_SIZE = { min: 8, max: 24, step: 1, default: 12 } as const;
export const SCROLLBACK = { min: 1000, max: 50_000, step: 1000, default: 5000 } as const;

export interface TerminalPreferences {
  readonly fontSizePx: number;
  readonly cursorStyle: CursorStyle;
  readonly cursorBlink: boolean;
  readonly scrollback: number;
}

export const TERMINAL_PREFERENCES_KEY = "hilo.settings.terminal.v1";
const DEFAULTS: TerminalPreferences = {
  fontSizePx: TERMINAL_FONT_SIZE.default,
  cursorStyle: "Block",
  cursorBlink: true,
  scrollback: SCROLLBACK.default,
};

function bounded(value: unknown, range: { min: number; max: number; default: number }): number {
  return typeof value === "number" && Number.isFinite(value)
    ? Math.max(range.min, Math.min(range.max, Math.round(value)))
    : range.default;
}

/** Read when a terminal is created; the Settings window writes it from another document. */
export function readTerminalPreferences(doc: Document): TerminalPreferences {
  try {
    const data = JSON.parse(browserStorage(doc)?.getItem(TERMINAL_PREFERENCES_KEY) ?? "null");
    return {
      fontSizePx: bounded(data?.fontSizePx, TERMINAL_FONT_SIZE),
      cursorStyle: CURSOR_STYLES.find((s) => s === data?.cursorStyle) ?? DEFAULTS.cursorStyle,
      cursorBlink: data?.cursorBlink !== false,
      scrollback: bounded(data?.scrollback, SCROLLBACK),
    };
  } catch {
    return DEFAULTS;
  }
}

export function saveTerminalPreferences(doc: Document, next: TerminalPreferences): void {
  try {
    browserStorage(doc)?.setItem(TERMINAL_PREFERENCES_KEY, JSON.stringify(next));
  } catch {
    /* The choice still applies while Settings stays open. */
  }
}
