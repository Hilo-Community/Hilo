// @vitest-environment happy-dom
import { afterEach, describe, expect, it } from "vitest";
import { CodePanel } from "../../src/settings/panels/code-panel.js";
import {
  matchesIgnored,
  readCodePreferences,
} from "../../src/stores/preferences/code-preferences.js";

describe("CodePanel", () => {
  afterEach(() => localStorage.clear());

  it("saves the suggestion options", () => {
    const panel = new CodePanel(document);
    for (const button of panel.element.querySelectorAll<HTMLButtonElement>('[role="switch"]'))
      button.click();
    const input = panel.element.querySelector<HTMLInputElement>(
      'input[aria-label="Ignored Files"]',
    );
    if (!input) throw new Error("Missing Ignored Files field");
    input.value = "*.md";
    input.dispatchEvent(new Event("input", { bubbles: true }));
    expect(readCodePreferences(document)).toEqual({
      partialAccept: true,
      suggestInComments: false,
      ignoredFiles: "*.md",
    });
    panel.destroy();
  });

  it("matches ignored files by name or by path", () => {
    expect(matchesIgnored("docs/readme.md", "*.md")).toBe(true);
    expect(matchesIgnored("src/generated/api.ts", "**/generated/**")).toBe(true);
    expect(matchesIgnored("generated/api.ts", "**/generated/**")).toBe(true);
    expect(matchesIgnored("src/a/b.ts", "src/*.ts")).toBe(false);
    expect(matchesIgnored("src/a.ts", "")).toBe(false);
  });
});
