import {
  copyLineDown,
  copyLineUp,
  cursorPageDown,
  deleteLine,
  redo,
  toggleLineComment,
  undo,
} from "@codemirror/commands";
import { openSearchPanel, selectNextOccurrence } from "@codemirror/search";
import { type Compartment, type Extension, Prec } from "@codemirror/state";
import type { Command } from "@codemirror/view";
import { type KeyBinding, keymap } from "@codemirror/view";
import { vimEditing } from "../core/vim.js";
import type { DeclarativeVsixTheme } from "../theme/editor-theme.js";

export type KeymapPresetId = "VsCode" | "Vim" | "JetBrains";

export interface Cm6TranslatedKeybinding {
  readonly rawKey: string;
  readonly cm6Key: string;
  readonly command: string;
  readonly whenClause?: string | undefined;
}

export interface DeclarativeVsixSnippet {
  readonly language: string;
  readonly name: string;
  readonly prefix: string;
  readonly body: readonly string[];
  readonly description?: string | undefined;
}

export interface DeclarativeVsixBundle {
  readonly extensionId: string;
  readonly displayName: string;
  readonly version: string;
  readonly themes: readonly DeclarativeVsixTheme[];
  readonly iconThemes: readonly string[];
  readonly snippets: readonly DeclarativeVsixSnippet[];
  readonly keybindings: readonly Cm6TranslatedKeybinding[];
  readonly imperativeEntrypointQuarantined: boolean;
  readonly executedJsEntrypoints: 0;
}

/**
 * Translate a VS Code / Cursor keybinding string (e.g. `"ctrl+shift+p"` or `"cmd+k cmd+s"`)
 * into CodeMirror 6 keybinding format (`"Mod-Shift-p"`, `"Mod-k Mod-s"`).
 */
export function translateVsCodeKeyToCm6(rawKey: string): string {
  return rawKey
    .trim()
    .split(/\s+/)
    .filter((chord) => chord.length > 0)
    .map((chord) =>
      chord
        .split("+")
        .filter((part) => part.length > 0)
        .map((part) => {
          const lower = part.trim().toLowerCase();
          switch (lower) {
            case "cmd":
            case "ctrl":
            case "meta":
            case "ctrlcmd":
            case "cmdorctrl":
              return "Mod";
            case "shift":
              return "Shift";
            case "alt":
            case "opt":
            case "option":
              return "Alt";
            case "enter":
            case "return":
              return "Enter";
            case "esc":
            case "escape":
              return "Escape";
            case "backspace":
              return "Backspace";
            case "delete":
            case "del":
              return "Delete";
            case "tab":
              return "Tab";
            case "space":
              return "Space";
            case "up":
            case "arrowup":
              return "ArrowUp";
            case "down":
            case "arrowdown":
              return "ArrowDown";
            case "left":
            case "arrowleft":
              return "ArrowLeft";
            case "right":
            case "arrowright":
              return "ArrowRight";
            default:
              return lower;
          }
        })
        .join("-"),
    )
    .join(" ");
}

/**
 * Expand a VS Code snippet body (replacing `${1:default}` with `default` and `$0` with cursor position).
 */
export function renderSnippetTemplate(bodyLines: readonly string[]): {
  readonly text: string;
  readonly cursorRelativeOffset: number;
} {
  const joined = bodyLines.join("\n");
  const withPlaceholders = joined.replace(/\$\{\d+:([^}]+)\}/g, "$1").replace(/\$\{\d+\}/g, "");
  const zeroIdx = withPlaceholders.indexOf("$0");
  if (zeroIdx >= 0) {
    const clean = withPlaceholders.replace("$0", "");
    return { text: clean, cursorRelativeOffset: zeroIdx };
  }
  return { text: withPlaceholders, cursorRelativeOffset: withPlaceholders.length };
}

/**
 * Canonical preset command table for `VS Code`, `Vim`, and `JetBrains` keymaps in CodeMirror 6.
 */
export const KEYMAP_PRESET_BINDINGS: Record<KeymapPresetId, readonly Cm6TranslatedKeybinding[]> = {
  VsCode: [
    {
      rawKey: "ctrl+shift+p",
      cm6Key: "Mod-Shift-p",
      command: "workbench.action.showCommands",
    },
    {
      rawKey: "ctrl+p",
      cm6Key: "Mod-p",
      command: "workbench.action.quickOpen",
    },
    {
      rawKey: "ctrl+/",
      cm6Key: "Mod-/",
      command: "editor.action.commentLine",
    },
    {
      rawKey: "alt+shift+f",
      cm6Key: "Alt-Shift-f",
      command: "editor.action.formatDocument",
    },
  ],
  Vim: [
    {
      rawKey: "escape",
      cm6Key: "Escape",
      command: "vim.enterNormalMode",
    },
    {
      rawKey: "ctrl+r",
      cm6Key: "Mod-r",
      command: "vim.redo",
    },
    {
      rawKey: "ctrl+w",
      cm6Key: "Mod-w",
      command: "vim.windowPrefix",
    },
    {
      rawKey: "ctrl+f",
      cm6Key: "Mod-f",
      command: "vim.pageDown",
    },
  ],
  JetBrains: [
    {
      rawKey: "alt+enter",
      cm6Key: "Alt-Enter",
      command: "jetbrains.showIntentionActions",
    },
    {
      rawKey: "ctrl+d",
      cm6Key: "Mod-d",
      command: "jetbrains.duplicateLine",
    },
    {
      rawKey: "ctrl+y",
      cm6Key: "Mod-y",
      command: "jetbrains.deleteLine",
    },
    {
      rawKey: "ctrl+alt+l",
      cm6Key: "Mod-Alt-l",
      command: "jetbrains.reformatCode",
    },
  ],
};

const editorCommands = new Map<string, Command>([
  ["editor.action.commentLine", toggleLineComment],
  ["editor.action.copyLinesDownAction", copyLineDown],
  ["editor.action.copyLinesUpAction", copyLineUp],
  ["editor.action.deleteLines", deleteLine],
  ["editor.action.addSelectionToNextFindMatch", selectNextOccurrence],
  ["actions.find", openSearchPanel],
  ["editor.action.startFindReplaceAction", openSearchPanel],
  ["jetbrains.duplicateLine", copyLineDown],
  ["jetbrains.deleteLine", deleteLine],
  ["vim.redo", redo],
  ["vim.pageDown", cursorPageDown],
  ["undo", undo],
  ["redo", redo],
]);

export function createKeymapExtension(
  preset: KeymapPresetId,
  customBindings: readonly Cm6TranslatedKeybinding[],
  onCommandTriggered?: (command: string, cm6Key: string) => boolean,
): Extension {
  const merged = [...customBindings, ...KEYMAP_PRESET_BINDINGS[preset]];
  const cmBindings: KeyBinding[] = merged.map((entry) => ({
    key: entry.cm6Key,
    run: (view) => {
      const condition = entry.whenClause?.trim();
      if (
        condition &&
        (!(condition === "editorTextFocus" || condition === "editorFocus") || !view.hasFocus)
      )
        return false;
      const action = editorCommands.get(entry.command);
      if (action && !action(view)) return false;
      const handled = onCommandTriggered?.(entry.command, entry.cm6Key);
      return action !== undefined || handled === true;
    },
  }));
  return [Prec.high(keymap.of(cmBindings)), preset === "Vim" ? vimEditing : []];
}

export function createKeymapCompartmentExtension(
  compartment: Compartment,
  preset: KeymapPresetId,
  customBindings: readonly Cm6TranslatedKeybinding[],
  onCommandTriggered?: (command: string, cm6Key: string) => boolean,
): Extension {
  return compartment.of(createKeymapExtension(preset, customBindings, onCommandTriggered));
}
