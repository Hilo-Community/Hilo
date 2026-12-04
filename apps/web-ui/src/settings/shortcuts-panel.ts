import type { PromptInput } from "@hilo/editor-cm6";
import { isMacPlatform } from "../cockpit/panels/panel-shortcuts.js";
import { card, textField } from "./controls.js";

/**
 * The shortcuts Hilo binds today, as [action, macOS keys, other keys]. Kept next to nothing that
 * can rebind them: see cockpit/shell/shell-shortcuts.ts, panels/panel-shortcuts.ts,
 * inspector/debug-panel.ts and packages/editor-cm6.
 */
const SHORTCUTS = [
  [
    "General",
    [
      ["Open Settings", "⌘,", "Ctrl+,"],
      ["Save file", "⌘S", "Ctrl+S"],
      ["Show sessions", "⌘1", "Ctrl+1"],
      ["Search the workspace", "⌘2", "Ctrl+2"],
      ["Show or hide the file tree", "⇧⌘E", "Ctrl+Shift+E"],
      ["Go to the terminal", "⌘J or ⌃`", "Ctrl+J or Ctrl+`"],
      ["Previous or next session", "⌥← ⌥→", "Alt+← Alt+→"],
      ["Search settings", "⌘F", "Ctrl+F"],
    ],
  ],
  [
    "Agent Chat",
    [
      ["New line", "⇧↩", "Shift+Enter"],
      ["Reload the agent", "⌥⌘R", "Ctrl+Alt+R"],
      ["Sign in again", "⌥⌘A", "Ctrl+Alt+A"],
      ["Log out", "⌥⌘O", "Ctrl+Alt+O"],
      ["Close the panel", "⌥⌘W", "Ctrl+Alt+W"],
    ],
  ],
  [
    "Editor",
    [
      ["Go to definition", "F12", "F12"],
      ["Toggle breakpoint", "F9", "F9"],
      ["Accept suggestion", "⇥", "Tab"],
      ["Dismiss suggestion", "Esc", "Esc"],
      ["Accept next word (if Partial Accepts is on)", "⌘→", "Ctrl+→"],
    ],
  ],
  [
    "Debugging",
    [
      ["Start or continue", "F5", "F5"],
      ["Stop", "⇧F5", "Shift+F5"],
      ["Pause", "F6", "F6"],
      ["Step over", "F10", "F10"],
      ["Step into", "F11", "F11"],
      ["Step out", "⇧F11", "Shift+F11"],
    ],
  ],
] as const;

/** A searchable list of the keyboard shortcuts; they cannot be changed yet. */
export class ShortcutsPanel {
  readonly element: HTMLElement;
  private readonly list: HTMLElement;
  private readonly searchInput: PromptInput;

  constructor(private readonly doc: Document) {
    this.element = doc.createElement("section");
    this.element.className = "hilo-general";
    this.element.setAttribute("aria-label", "Keyboard Shortcuts");
    const title = doc.createElement("h2");
    title.textContent = "Keyboard Shortcuts";
    const search = textField(doc, {
      placeholder: "Search shortcuts…",
      ariaLabel: "Search shortcuts",
      search: true,
      onChange: (text) => this.render(text),
    });
    this.searchInput = search.input;
    this.list = doc.createElement("div");
    this.list.className = "hilo-shortcut-list";
    this.element.append(title, search.element, this.list);
    this.render("");
  }

  destroy(): void {
    this.searchInput.destroy();
    this.element.remove();
  }

  private render(query: string): void {
    const needle = query.trim().toLocaleLowerCase();
    const mac = isMacPlatform(this.doc);
    const content: HTMLElement[] = [];
    for (const [group, entries] of SHORTCUTS) {
      const rows = entries.flatMap(([action, macKeys, otherKeys]) => {
        const keys = mac ? macKeys : otherKeys;
        if (needle && !`${group} ${action} ${keys}`.toLocaleLowerCase().includes(needle)) return [];
        const element = this.doc.createElement("div");
        element.className = "hilo-general-row";
        const name = this.doc.createElement("span");
        name.textContent = action;
        const key = this.doc.createElement("kbd");
        key.textContent = keys;
        element.append(name, key);
        return [element];
      });
      if (!rows.length) continue;
      const heading = this.doc.createElement("h3");
      heading.textContent = group;
      content.push(heading, card(this.doc, ...rows));
    }
    if (!content.length) {
      const empty = this.doc.createElement("p");
      empty.textContent = "No shortcuts match.";
      content.push(empty);
    }
    this.list.replaceChildren(...content);
  }
}
