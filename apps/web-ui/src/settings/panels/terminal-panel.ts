import {
  CURSOR_STYLES,
  type CursorStyle,
  SCROLLBACK,
  TERMINAL_FONT_SIZE,
  type TerminalPreferences,
  readTerminalPreferences,
  saveTerminalPreferences,
} from "../../stores/preferences/terminal-preferences.js";
import { Picker, card, row, stepper, toggle } from "../controls.js";

/** How new terminals look and how much they remember. */
export class TerminalPanel {
  readonly element: HTMLElement;
  private readonly picker: Picker<CursorStyle>;

  constructor(doc: Document) {
    let state = readTerminalPreferences(doc);
    const save = (change: Partial<TerminalPreferences>) => {
      state = { ...state, ...change };
      saveTerminalPreferences(doc, state);
    };
    this.element = doc.createElement("section");
    this.element.className = "hilo-general";
    this.element.setAttribute("aria-label", "Terminal");
    const title = doc.createElement("h2");
    title.textContent = "Terminal";
    const heading = doc.createElement("h3");
    heading.textContent = "Applies to new terminals";
    this.picker = new Picker<CursorStyle>(doc, {
      label: "Cursor Style",
      labelId: "hilo-general-cursor-style-label",
      values: CURSOR_STYLES,
      current: state.cursorStyle,
      checkAtEnd: true,
      onChoose: (cursorStyle) => save({ cursorStyle }),
    });
    this.element.append(
      title,
      heading,
      card(
        doc,
        row(
          doc,
          "terminal-size",
          "Font Size",
          "Size of the text in terminals",
          stepper(doc, "Font Size", TERMINAL_FONT_SIZE, state.fontSizePx, "", (fontSizePx) =>
            save({ fontSizePx }),
          ),
        ),
        row(doc, "cursor-style", "Cursor Style", "Shape of the cursor", this.picker.element),
        row(
          doc,
          "cursor-blink",
          "Cursor Blinking",
          "Blink the cursor while the terminal is focused",
          toggle(doc, state.cursorBlink, "hilo-general-cursor-blink-label", (cursorBlink) =>
            save({ cursorBlink }),
          ),
        ),
        row(
          doc,
          "scrollback",
          "Scrollback",
          "Lines of history each terminal keeps",
          stepper(doc, "Scrollback", SCROLLBACK, state.scrollback, "", (scrollback) =>
            save({ scrollback }),
          ),
        ),
      ),
    );
  }

  destroy(): void {
    this.picker.close();
    this.element.remove();
  }
}
