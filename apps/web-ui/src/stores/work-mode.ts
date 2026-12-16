import { browserStorage } from "./preferences/ui-preferences.js";

export const WORK_MODES = ["Create", "Learn", "Develop", "Infrastructure", "Data"] as const;
export type WorkMode = (typeof WORK_MODES)[number];

export const WORK_MODE_KEY = "hilo.settings.mode.v1";
/** Fired on the window when Settings changes the mode in the same document. */
const WORK_MODE_EVENT = "hilo:work-mode";

/** The mode last chosen in Settings, or `null` when none was ever saved. */
export function readWorkMode(doc: Document): WorkMode | null {
  try {
    const saved = browserStorage(doc)?.getItem(WORK_MODE_KEY);
    return WORK_MODES.find((m) => m === saved) ?? null;
  } catch {
    return null;
  }
}

/**
 * Saves the mode. With `notify`, a workspace in this document applies it at once; one in another
 * window (the desktop Settings window is its own document) hears it through the `storage` event.
 */
export function saveWorkMode(doc: Document, mode: WorkMode, notify = true): void {
  try {
    browserStorage(doc)?.setItem(WORK_MODE_KEY, mode);
  } catch {
    /* The choice still applies to this document through the event below. */
  }
  if (notify) doc.defaultView?.dispatchEvent(new CustomEvent(WORK_MODE_EVENT, { detail: mode }));
}

/** Calls `onChange` whenever Settings picks a mode, in this window or another one. */
export function watchWorkMode(doc: Document, onChange: (mode: WorkMode) => void): () => void {
  const win = doc.defaultView;
  const onLocal = (event: Event): void => {
    const mode = WORK_MODES.find((m) => m === (event as CustomEvent).detail);
    if (mode) onChange(mode);
  };
  const onStorage = (event: StorageEvent): void => {
    if (event.key !== WORK_MODE_KEY) return;
    const mode = WORK_MODES.find((m) => m === event.newValue);
    if (mode) onChange(mode);
  };
  win?.addEventListener(WORK_MODE_EVENT, onLocal);
  win?.addEventListener("storage", onStorage);
  return () => {
    win?.removeEventListener(WORK_MODE_EVENT, onLocal);
    win?.removeEventListener("storage", onStorage);
  };
}
