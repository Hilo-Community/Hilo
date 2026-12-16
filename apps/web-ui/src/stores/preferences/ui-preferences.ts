import { PANEL_DIMENSIONS, type PanelSide } from "../../layout/panel-geometry.js";
import { AtomicStore } from "../atomic-store.js";
export type { PanelSide } from "../../layout/panel-geometry.js";

export const UI_PREFERENCES_KEY = "hilo.uiPreferences.v1";
export type Theme = "dark" | "light" | "system";
export const TOOL_DENSITIES = ["compact", "normal", "detailed"] as const;
export type ToolDensity = (typeof TOOL_DENSITIES)[number];
export const CHAT_WIDTH = { minPx: 600, maxPx: 1400, stepPx: 20, defaultPx: 820 } as const;
export const ZOOM = { min: 50, max: 200, step: 10, default: 100 } as const;
export const CODE_FONT_SIZE = { min: 10, max: 24, step: 1, default: 13 } as const;
/** CSS stacks by menu name; an empty stack keeps Hilo's own font. */
export const UI_FONTS = {
  "System font": "",
  Inter: "Inter, sans-serif",
  "Helvetica Neue": '"Helvetica Neue", sans-serif',
  "Avenir Next": '"Avenir Next", sans-serif',
} as const;
export const CODE_FONTS = {
  Default: "",
  Menlo: "Menlo, monospace",
  Monaco: "Monaco, monospace",
  "SF Mono": '"SF Mono", monospace',
  "Andale Mono": '"Andale Mono", monospace',
  "Courier New": '"Courier New", monospace',
} as const;
export type UiFont = keyof typeof UI_FONTS;
export type CodeFont = keyof typeof CODE_FONTS;
export const REDUCE_MOTION = ["system", "on", "off"] as const;
export type ReduceMotion = (typeof REDUCE_MOTION)[number];
export interface UiPreferencesState {
  readonly sidebarWidthPx: number | null;
  readonly inspectorWidthPx: number | null;
  readonly treeHidden: boolean;
  readonly theme: Theme;
  readonly toolDensity: ToolDensity;
  readonly chatWidthPx: number;
  readonly codeWrap: boolean;
  readonly diffBackgrounds: boolean;
  readonly zoomPercent: number;
  readonly codeFontSizePx: number;
  readonly uiFont: UiFont;
  readonly codeFont: CodeFont;
  readonly fontSmoothing: boolean;
  readonly followHighContrast: boolean;
  readonly reduceMotion: ReduceMotion;
  readonly confetti: boolean;
}
/** The preferences that only change how things look, set from the Appearance page. */
export type Appearance = Pick<
  UiPreferencesState,
  | "theme"
  | "toolDensity"
  | "chatWidthPx"
  | "codeWrap"
  | "diffBackgrounds"
  | "zoomPercent"
  | "codeFontSizePx"
  | "uiFont"
  | "codeFont"
  | "fontSmoothing"
  | "followHighContrast"
  | "reduceMotion"
  | "confetti"
>;
const APPEARANCE_KEYS: readonly (keyof Appearance)[] = [
  "theme",
  "toolDensity",
  "chatWidthPx",
  "codeWrap",
  "diffBackgrounds",
  "zoomPercent",
  "codeFontSizePx",
  "uiFont",
  "codeFont",
  "fontSmoothing",
  "followHighContrast",
  "reduceMotion",
  "confetti",
];
type PreferencesStorage = Pick<Storage, "getItem" | "setItem" | "removeItem">;
const DEFAULTS: UiPreferencesState = {
  sidebarWidthPx: null,
  inspectorWidthPx: null,
  treeHidden: false,
  theme: "dark",
  toolDensity: "normal",
  chatWidthPx: CHAT_WIDTH.defaultPx,
  codeWrap: false,
  diffBackgrounds: true,
  zoomPercent: ZOOM.default,
  codeFontSizePx: CODE_FONT_SIZE.default,
  uiFont: "System font",
  codeFont: "Default",
  fontSmoothing: true,
  followHighContrast: true,
  reduceMotion: "system",
  confetti: false,
};
const LEGACY_KEYS = {
  sidebarWidthPx: "hilo.sidebarWidthPx",
  inspectorWidthPx: "hilo.inspectorWidthPx",
  treeHidden: "hilo.treeHidden",
} as const;

/** Storage can be denied even when accessing the localStorage property itself. */
export function browserStorage(doc: Document): Storage | undefined {
  try {
    return doc.defaultView?.localStorage;
  } catch {
    return undefined;
  }
}
function width(value: unknown, panel: PanelSide): number | null {
  const { minPx, maxPx } = PANEL_DIMENSIONS[panel];
  return typeof value === "number" && Number.isFinite(value) && value > 0
    ? Math.max(minPx, Math.min(maxPx, Math.round(value)))
    : null;
}
function chatWidth(value: unknown): number {
  return typeof value === "number" && Number.isFinite(value)
    ? Math.max(CHAT_WIDTH.minPx, Math.min(CHAT_WIDTH.maxPx, Math.round(value)))
    : CHAT_WIDTH.defaultPx;
}
function bounded(value: unknown, range: { min: number; max: number; default: number }): number {
  return typeof value === "number" && Number.isFinite(value)
    ? Math.max(range.min, Math.min(range.max, Math.round(value)))
    : range.default;
}
function fontName<T extends object>(value: unknown, fonts: T, fallback: keyof T): keyof T {
  return typeof value === "string" && Object.hasOwn(fonts, value) ? (value as keyof T) : fallback;
}
function read(storage?: PreferencesStorage): UiPreferencesState {
  try {
    const raw = storage?.getItem(UI_PREFERENCES_KEY);
    const data = raw
      ? JSON.parse(raw)
      : {
          sidebarWidthPx: Number(storage?.getItem(LEGACY_KEYS.sidebarWidthPx)),
          inspectorWidthPx: Number(storage?.getItem(LEGACY_KEYS.inspectorWidthPx)),
          treeHidden: storage?.getItem(LEGACY_KEYS.treeHidden) === "true",
        };
    if (!data || typeof data !== "object" || Array.isArray(data)) return DEFAULTS;
    return {
      sidebarWidthPx: width(data.sidebarWidthPx, "sidebar"),
      inspectorWidthPx: width(data.inspectorWidthPx, "inspector"),
      treeHidden: data.treeHidden === true,
      theme: data.theme === "light" || data.theme === "system" ? data.theme : "dark",
      toolDensity: TOOL_DENSITIES.find((d) => d === data.toolDensity) ?? DEFAULTS.toolDensity,
      chatWidthPx: chatWidth(data.chatWidthPx),
      codeWrap: data.codeWrap === true,
      diffBackgrounds: data.diffBackgrounds !== false,
      zoomPercent: bounded(data.zoomPercent, ZOOM),
      codeFontSizePx: bounded(data.codeFontSizePx, CODE_FONT_SIZE),
      uiFont: fontName(data.uiFont, UI_FONTS, "System font"),
      codeFont: fontName(data.codeFont, CODE_FONTS, "Default"),
      fontSmoothing: data.fontSmoothing !== false,
      followHighContrast: data.followHighContrast !== false,
      reduceMotion: REDUCE_MOTION.find((m) => m === data.reduceMotion) ?? DEFAULTS.reduceMotion,
      confetti: data.confetti === true,
    };
  } catch {
    return DEFAULTS;
  }
}
/** One versioned, validated persistence boundary for viewer-only UI preferences. */
export class UiPreferences extends AtomicStore<UiPreferencesState> {
  constructor(private readonly storage?: PreferencesStorage) {
    super(read(storage));
    // Remove legacy keys only after the consolidated value is safely written.
    this.persist();
  }
  setPanelWidth(panel: PanelSide, value: number | null, remember = true): void {
    const key = panel === "sidebar" ? "sidebarWidthPx" : "inspectorWidthPx";
    const next = value === null ? null : width(value, panel);
    this.setState((previous) => (previous[key] === next ? previous : { ...previous, [key]: next }));
    if (remember) this.persist();
  }
  setTreeHidden(hidden: boolean): void {
    this.setState((previous) =>
      previous.treeHidden === hidden ? previous : { ...previous, treeHidden: hidden },
    );
    this.persist();
  }
  setTheme(theme: Theme): void {
    this.setAppearance({ theme });
  }
  setAppearance(change: Partial<Appearance>): void {
    this.setState((previous) => {
      const next = { ...previous, ...change };
      next.chatWidthPx = chatWidth(next.chatWidthPx);
      next.zoomPercent = bounded(next.zoomPercent, ZOOM);
      next.codeFontSizePx = bounded(next.codeFontSizePx, CODE_FONT_SIZE);
      const same = Object.keys(change).every(
        (key) => previous[key as keyof Appearance] === next[key as keyof Appearance],
      );
      return same ? previous : next;
    });
    this.persist();
  }
  private persist(): void {
    try {
      this.storage?.setItem(UI_PREFERENCES_KEY, JSON.stringify(this.getState()));
      for (const key of Object.values(LEGACY_KEYS)) this.storage?.removeItem(key);
    } catch {
      /* Preferences remain usable in memory if storage is denied or full. */
    }
  }
}

const LIGHT_QUERY = "(prefers-color-scheme: light)";
const CONTRAST_QUERY = "(prefers-contrast: more)";
const MOTION_QUERY = "(prefers-reduced-motion: reduce)";

function applyAppearance(doc: Document, state: Appearance): void {
  const root = doc.documentElement;
  const light =
    state.theme === "light" ||
    (state.theme === "system" && doc.defaultView?.matchMedia?.(LIGHT_QUERY).matches === true);
  if (light) root.setAttribute("data-theme", "light");
  else root.removeAttribute("data-theme");
  root.dataset.toolDensity = state.toolDensity;
  root.dataset.codeWrap = String(state.codeWrap);
  root.dataset.diffBackgrounds = String(state.diffBackgrounds);
  root.style.setProperty("--hilo-chat-width", `${state.chatWidthPx}px`);
  // Fonts are only overridden once changed, so every surface keeps its own default until then.
  const override = (attribute: string, property: string, value: string) => {
    root.toggleAttribute(attribute, value !== "");
    if (value) root.style.setProperty(property, value);
    else root.style.removeProperty(property);
  };
  override("data-ui-font", "--hilo-ui-font", UI_FONTS[state.uiFont]);
  override("data-code-font", "--hilo-code-font", CODE_FONTS[state.codeFont]);
  override(
    "data-code-size",
    "--hilo-code-size",
    state.codeFontSizePx === CODE_FONT_SIZE.default ? "" : `${state.codeFontSizePx}px`,
  );
  root.dataset.fontSmoothing = String(state.fontSmoothing);
  const system = (query: string) => doc.defaultView?.matchMedia?.(query).matches === true;
  root.dataset.highContrast = String(state.followHighContrast && system(CONTRAST_QUERY));
  root.dataset.reduceMotion = String(
    state.reduceMotion === "on" || (state.reduceMotion === "system" && system(MOTION_QUERY)),
  );
}

/**
 * Applies the persisted appearance (theme and conversation options) to `doc` now, keeps it applied
 * as `preferences` changes, and mirrors a change made to the same preference in another window
 * (the desktop app's Settings window is a separate native window with its own `UiPreferences`
 * instance over the same storage).
 */
export function watchTheme(doc: Document, preferences: UiPreferences): () => void {
  const apply = () => applyAppearance(doc, preferences.getState());
  apply();
  const unsubscribe = preferences.subscribeSelector(
    (state) => APPEARANCE_KEYS.map((key) => state[key]).join(),
    apply,
  );
  const win = doc.defaultView;
  const onStorage = (event: StorageEvent): void => {
    if (event.key !== null && event.key !== UI_PREFERENCES_KEY) return;
    const stored = read(win?.localStorage);
    preferences.setAppearance(Object.fromEntries(APPEARANCE_KEYS.map((key) => [key, stored[key]])));
  };
  win?.addEventListener("storage", onStorage);
  // "System" choices follow the operating system while the app is open.
  const media = [LIGHT_QUERY, CONTRAST_QUERY, MOTION_QUERY].flatMap((query) => {
    const list = win?.matchMedia?.(query);
    return list ? [list] : [];
  });
  for (const list of media) list.addEventListener?.("change", apply);
  return () => {
    unsubscribe();
    win?.removeEventListener("storage", onStorage);
    for (const list of media) list.removeEventListener?.("change", apply);
  };
}

/** The zoom the desktop app gives its window (the web page itself cannot zoom its webview). */
export function readUiZoom(doc: Document): number {
  return read(browserStorage(doc)).zoomPercent / 100;
}
