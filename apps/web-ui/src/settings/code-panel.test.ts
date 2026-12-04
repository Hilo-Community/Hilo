// @vitest-environment happy-dom
import { promptInputOf } from "@hilo/editor-cm6";
import { afterEach, describe, expect, it } from "vitest";
import { matchesIgnored, readCodePreferences } from "../state/code-preferences.js";
import { CodePanel } from "./code-panel.js";

describe("CodePanel", () => {
  afterEach(() => localStorage.clear());

  it("saves the suggestion options", () => {
    const panel = new CodePanel(document);
    for (const button of panel.element.querySelectorAll<HTMLButtonElement>('[role="switch"]'))
      button.click();
    promptInputOf(
      panel.element.querySelector('[aria-label="Ignored Files"]')?.closest(".cm-editor") ?? null,
    )?.setText("*.md");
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
