// @vitest-environment happy-dom
import { afterEach, describe, expect, it } from "vitest";
import { ShortcutsPanel } from "../../src/settings/panels/shortcuts-panel.js";
import { TerminalPanel } from "../../src/settings/panels/terminal-panel.js";
import { readTerminalPreferences } from "../../src/stores/preferences/terminal-preferences.js";

describe("Terminal and Keyboard Shortcuts settings", () => {
  afterEach(() => localStorage.clear());

  it("saves the terminal options", () => {
    const panel = new TerminalPanel(document);
    panel.element.querySelector<HTMLButtonElement>('[aria-label="Increase Font Size"]')?.click();
    panel.element.querySelector<HTMLButtonElement>('[role="switch"]')?.click();
    [...panel.element.querySelectorAll<HTMLButtonElement>('[role="menuitemradio"]')]
      .find((item) => item.textContent === "Bar")
      ?.click();
    expect(readTerminalPreferences(document)).toEqual({
      fontSizePx: 13,
      cursorStyle: "Bar",
      cursorBlink: false,
      scrollback: 5000,
    });
    panel.destroy();
  });

  it("filters the shortcuts", () => {
    const panel = new ShortcutsPanel(document);
    const rows = () => panel.element.querySelectorAll(".hilo-general-row").length;
    const all = rows();
    const input = panel.element.querySelector<HTMLInputElement>(
      'input[aria-label="Search shortcuts"]',
    );
    if (!input) throw new Error("Missing Search shortcuts field");
    input.value = "breakpoint";
    input.dispatchEvent(new Event("input", { bubbles: true }));
    expect(rows()).toBe(1);
    expect(all).toBeGreaterThan(10);
    input.value = "zzzz";
    input.dispatchEvent(new Event("input", { bubbles: true }));
    expect(panel.element.textContent).toContain("No shortcuts match.");
    panel.destroy();
  });
});
