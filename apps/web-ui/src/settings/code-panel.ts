import type { PromptInput } from "@hilo/editor-cm6";
import {
  type CodePreferences,
  readCodePreferences,
  saveCodePreferences,
} from "../state/code-preferences.js";
import { card, row, textField, toggle } from "./controls.js";

/** How suggestions behave in the editor, and what Hilo does to understand the code. */
export class CodePanel {
  readonly element: HTMLElement;
  private readonly ignoredInput: PromptInput;

  constructor(doc: Document) {
    let state = readCodePreferences(doc);
    const save = (change: Partial<CodePreferences>) => {
      state = { ...state, ...change };
      saveCodePreferences(doc, state);
    };
    this.element = doc.createElement("section");
    this.element.className = "hilo-general";
    this.element.setAttribute("aria-label", "Code Intelligence");
    const heading = (text: string, level: "h2" | "h3" = "h3") => {
      const element = doc.createElement(level);
      element.textContent = text;
      return element;
    };

    const ignored = textField(doc, {
      placeholder: "e.g., *.md, **/generated/**",
      ariaLabel: "Ignored Files",
      value: state.ignoredFiles,
      className: "hilo-field--inline",
      onChange: (ignoredFiles) => save({ ignoredFiles }),
    });
    this.ignoredInput = ignored.input;

    this.element.append(
      heading("Code Intelligence", "h2"),
      heading("Tab"),
      card(
        doc,
        row(
          doc,
          "partial",
          "Partial Accepts",
          "Accept the next word of a suggestion with ⌘→",
          toggle(doc, state.partialAccept, "hilo-general-partial-label", (partialAccept) =>
            save({ partialAccept }),
          ),
        ),
        row(
          doc,
          "comments",
          "Suggestions While Commenting",
          "Allow suggestions inside comments",
          toggle(doc, state.suggestInComments, "hilo-general-comments-label", (value) =>
            save({ suggestInComments: value }),
          ),
        ),
        row(
          doc,
          "ignored",
          "Ignored Files",
          "Glob patterns for files that get no suggestions",
          ignored.element,
        ),
      ),
      // Facts, not switches (README.md, "Local context MCP server"; AGENTS.md, Workspace Trust).
      heading("Codebase"),
      card(
        doc,
        row(
          doc,
          "index",
          "Local Index",
          "Agents search the project through a read-only index built on this computer.",
        ),
      ),
      heading("Language Servers"),
      card(
        doc,
        row(
          doc,
          "trust",
          "Workspace Trust",
          "A project you have not trusted cannot start its own language servers.",
        ),
      ),
    );
  }

  destroy(): void {
    this.ignoredInput.destroy();
    this.element.remove();
  }
}
