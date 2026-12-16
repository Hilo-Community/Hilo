import { FitAddon } from "@xterm/addon-fit";
import { Terminal } from "@xterm/xterm";
import { readTerminalPreferences } from "../../stores/preferences/terminal-preferences.js";
import type { TerminalView } from "./terminal-pane.js";

/** xterm.js behind a terminal panel's `TerminalView`; same background as the other panels. */
export function createXtermView(): TerminalView {
  const document = globalThis.document;
  const palette = document?.defaultView?.getComputedStyle(document.documentElement);
  // The Terminal page of Settings; each new terminal reads it.
  const preferences = readTerminalPreferences(document);
  const terminal = new Terminal({
    cursorBlink: preferences.cursorBlink,
    cursorStyle: preferences.cursorStyle.toLowerCase() as "block" | "bar" | "underline",
    fontFamily:
      palette?.getPropertyValue("--font-terminal").trim() ||
      'Menlo, "SF Mono", Consolas, "Liberation Mono", monospace',
    fontSize: preferences.fontSizePx,
    scrollback: preferences.scrollback,
  });
  const fit = new FitAddon();
  terminal.loadAddon(fit);
  let container: HTMLElement | null = null;
  let themeObserver: MutationObserver | undefined;

  /**
   * Columns and rows that fill the container. The fit addon always keeps 14px free for a
   * scrollbar; with overlay scrollbars (macOS) that is an empty strip on the right, so once the
   * terminal has been drawn the grid is measured from its own cells and only a real scrollbar
   * is subtracted. Returns false when nothing could be measured.
   */
  const fitToCells = (): boolean => {
    const screen = container?.querySelector<HTMLElement>(".xterm-screen");
    const viewport = container?.querySelector<HTMLElement>(".xterm-viewport");
    if (!container || !screen || terminal.cols === 0 || terminal.rows === 0) return false;
    const drawn = screen.getBoundingClientRect();
    const cellWidth = drawn.width / terminal.cols;
    const cellHeight = drawn.height / terminal.rows;
    if (!(cellWidth > 0) || !(cellHeight > 0)) return false;
    const scrollbar = viewport ? viewport.offsetWidth - viewport.clientWidth : 0;
    // The room inside xterm's own padding (its element fills the container).
    const style = container.ownerDocument.defaultView?.getComputedStyle(
      terminal.element ?? container,
    );
    const pad = (side: string) =>
      Number.parseFloat(style?.getPropertyValue(`padding-${side}`) ?? "0") || 0;
    const width = container.clientWidth - pad("left") - pad("right") - scrollbar;
    const height = container.clientHeight - pad("top") - pad("bottom");
    const cols = Math.floor(width / cellWidth);
    const rows = Math.floor(height / cellHeight);
    if (cols < 2 || rows < 1) return false;
    if (cols !== terminal.cols || rows !== terminal.rows) terminal.resize(cols, rows);
    return true;
  };
  return {
    get cols() {
      return terminal.cols;
    },
    get rows() {
      return terminal.rows;
    },
    open: (element) => {
      container = element;
      const { documentElement: root, defaultView: win } = element.ownerDocument;
      let appliedLight: boolean | undefined;
      const updateTheme = () => {
        const light = root.dataset.theme === "light";
        if (light === appliedLight) return;
        appliedLight = light;

        // xterm needs resolved colors and repaints existing output when its theme changes.
        const style = win?.getComputedStyle(root);
        const color = (name: string, fallback: string) =>
          style?.getPropertyValue(name).trim() || fallback;
        const background = color("--color-main", light ? "#ffffff" : "#141414");
        const cursor = color("--color-text-primary", light ? "#242422" : "#f5f5f5");
        const thumb = light ? "0, 0, 0" : "255, 255, 255";
        terminal.options.minimumContrastRatio = light ? 4.5 : 1;
        terminal.options.theme = {
          background,
          foreground: color("--color-content-text", cursor),
          cursor,
          cursorAccent: background,
          selectionBackground: color("--color-selected", light ? "#e8e8e5" : "#323231"),
          scrollbarSliderBackground: `rgba(${thumb}, 0.32)`,
          scrollbarSliderHoverBackground: `rgba(${thumb}, 0.45)`,
          scrollbarSliderActiveBackground: `rgba(${thumb}, 0.55)`,
        };
      };
      updateTheme();
      terminal.open(element);
      if (win?.MutationObserver) {
        themeObserver = new win.MutationObserver(updateTheme);
        themeObserver.observe(root, { attributeFilter: ["data-theme"] });
      }
    },
    write: (data) => terminal.write(data),
    onData: (listener) => {
      terminal.onData(listener);
    },
    fit: () => {
      const before = `${terminal.cols}x${terminal.rows}`;
      try {
        // The addon gives the first size (before anything is drawn); the cells do the rest.
        if (!fitToCells()) fit.fit();
      } catch {
        // Not laid out yet (hidden): keep the current size.
      }
      return `${terminal.cols}x${terminal.rows}` !== before;
    },
    focus: () => terminal.focus(),
    dispose: () => {
      themeObserver?.disconnect();
      terminal.dispose();
    },
  };
}
