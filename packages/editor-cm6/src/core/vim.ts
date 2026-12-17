// Modal editing is scoped to the keymap compartment. Edits use standard CM transactions
// so undo, host synchronization and validation invalidation follow the normal path.
import {
  cursorCharBackwardLogical,
  cursorCharForwardLogical,
  cursorDocEnd,
  cursorDocStart,
  cursorGroupBackward,
  cursorGroupForwardWin,
  cursorLineDown,
  cursorLineEnd,
  cursorLineStart,
  cursorLineUp,
  deleteCharForward,
  deleteLine,
  insertNewlineAndIndent,
  redo,
  selectCharBackwardLogical,
  selectCharForwardLogical,
  selectDocEnd,
  selectGroupBackward,
  selectGroupForwardWin,
  selectLineDown,
  selectLineEnd,
  selectLineStart,
  selectLineUp,
  undo,
} from "@codemirror/commands";
import { findNext, findPrevious, openSearchPanel } from "@codemirror/search";
import { type Extension, Prec, StateEffect, StateField } from "@codemirror/state";
import { type Command, type EditorView, keymap, showPanel } from "@codemirror/view";

type Mode = "normal" | "insert" | "visual" | "d" | "g";
const switchMode = StateEffect.define<Mode>();
const mode = StateField.define<Mode>({
  create: () => "normal",
  update(current, tx) {
    for (const effect of tx.effects) if (effect.is(switchMode)) return effect.value;
    if (tx.docChanged && current !== "insert") return "normal";
    return current;
  },
});

function enter(view: EditorView, next: Mode) {
  view.dispatch({
    effects: switchMode.of(next),
    selection: { anchor: view.state.selection.main.head },
  });
}

const motions = new Map<string, [Command, Command]>([
  ["h", [cursorCharBackwardLogical, selectCharBackwardLogical]],
  ["l", [cursorCharForwardLogical, selectCharForwardLogical]],
  ["j", [cursorLineDown, selectLineDown]],
  ["k", [cursorLineUp, selectLineUp]],
  ["w", [cursorGroupForwardWin, selectGroupForwardWin]],
  ["b", [cursorGroupBackward, selectGroupBackward]],
  ["0", [cursorLineStart, selectLineStart]],
  ["$", [cursorLineEnd, selectLineEnd]],
  ["G", [cursorDocEnd, selectDocEnd]],
]);

const commands = new Map<string, Command>([
  ["u", undo],
  ["/", openSearchPanel],
  ["n", findNext],
  ["N", findPrevious],
]);

function handle(view: EditorView, event: KeyboardEvent): boolean {
  const current = view.state.field(mode);
  const key = event.key;
  if (event.isComposing || event.altKey || event.metaKey) return false;
  if (key === "Escape") {
    enter(view, "normal");
    return true;
  }
  if (current === "insert") return false;
  if (event.ctrlKey) {
    if (key !== "r") return false;
    redo(view);
    return true;
  }
  if (key.length !== 1) return false;
  if (current === "d" || current === "g") {
    enter(view, "normal");
    if (current === "d" && key === "d") deleteLine(view);
    if (current === "g" && key === "g") cursorDocStart(view);
    return true;
  }
  const motion = motions.get(key);
  if (motion) {
    motion[current === "visual" ? 1 : 0](view);
    return true;
  }
  if (current === "visual") {
    if ((key === "d" || key === "x") && !view.state.selection.main.empty) deleteCharForward(view);
    if (key === "v" || key === "d" || key === "x") enter(view, "normal");
    return true;
  }
  switch (key) {
    case "d":
    case "g":
    case "v":
      enter(view, key === "v" ? "visual" : key);
      break;
    case "a":
    case "A":
    case "i":
    case "I":
    case "o": {
      const head = view.state.selection.main.head;
      if (key === "a" && head < view.state.doc.lineAt(head).to) cursorCharForwardLogical(view);
      if (key === "I") cursorLineStart(view);
      if (key === "A" || key === "o") cursorLineEnd(view);
      enter(view, "insert");
      if (key === "o") insertNewlineAndIndent(view);
      break;
    }
    case "x": {
      const head = view.state.selection.main.head;
      if (head < view.state.doc.lineAt(head).to) deleteCharForward(view);
      break;
    }
    default:
      commands.get(key)?.(view);
  }
  // An unsupported printable key must never insert text in normal mode.
  return true;
}

export const vimEditing: Extension = [
  mode,
  Prec.high(keymap.of([{ any: handle }])),
  showPanel.of((view) => {
    const dom = view.dom.ownerDocument.createElement("div");
    dom.className = "hilo-vim-mode";
    dom.setAttribute("role", "status");
    const render = () => {
      const value = view.state.field(mode);
      dom.textContent = value === "d" || value === "g" ? `NORMAL · ${value}` : value.toUpperCase();
    };
    render();
    return {
      dom,
      update(update) {
        if (update.startState.field(mode, false) !== update.state.field(mode, false)) render();
      },
    };
  }),
];
