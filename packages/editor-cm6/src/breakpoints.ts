import {
  type EditorState,
  type Extension,
  RangeSet,
  StateEffect,
  StateField,
} from "@codemirror/state";
import {
  Decoration,
  type DecorationSet,
  EditorView,
  GutterMarker,
  type KeyBinding,
  gutter,
} from "@codemirror/view";

/** Replaces every breakpoint (1-based line numbers); used when another file is shown. */
export const setBreakpointsEffect = StateEffect.define<readonly number[]>();
const toggleBreakpointEffect = StateEffect.define<number>();

class BreakpointMarker extends GutterMarker {
  override toDOM(view: EditorView): Node {
    const dot = view.dom.ownerDocument.createElement("span");
    dot.className = "cm-hilo-breakpoint";
    dot.setAttribute("aria-label", "Breakpoint");
    return dot;
  }
}
const marker = new BreakpointMarker();

/** Breakpoints, at the start of their line; they move with the text like any position. */
export const breakpointsField = StateField.define<RangeSet<GutterMarker>>({
  create: () => RangeSet.empty,
  update(set, tr) {
    let next = set.map(tr.changes);
    for (const effect of tr.effects) {
      if (effect.is(setBreakpointsEffect)) {
        const doc = tr.state.doc;
        const starts = [...new Set(effect.value)]
          .filter((line) => line >= 1 && line <= doc.lines)
          .map((line) => doc.line(line).from)
          .sort((a, b) => a - b);
        next = RangeSet.of(starts.map((from) => marker.range(from)));
      } else if (effect.is(toggleBreakpointEffect)) {
        const from = effect.value;
        let present = false;
        next.between(from, from, () => {
          present = true;
        });
        next = present
          ? next.update({ filter: (start) => start !== from })
          : next.update({ add: [marker.range(from)] });
      }
    }
    return next;
  },
});

/** Where a paused program stands (1-based line), or null when it is not paused in this file. */
export const setExecutionLineEffect = StateEffect.define<number | null>();

const executionLine = Decoration.line({ class: "cm-hilo-execution-line" });

class ExecutionMarker extends GutterMarker {
  override toDOM(view: EditorView): Node {
    const arrow = view.dom.ownerDocument.createElement("span");
    arrow.className = "cm-hilo-execution-marker";
    arrow.setAttribute("aria-label", "Paused here");
    return arrow;
  }
}
const executionMarker = new ExecutionMarker();

/** The paused line: highlighted, with an arrow in the breakpoint gutter; it follows edits. */
export const executionLineField = StateField.define<DecorationSet>({
  create: () => Decoration.none,
  update(set, tr) {
    let next = set.map(tr.changes);
    for (const effect of tr.effects) {
      if (!effect.is(setExecutionLineEffect)) continue;
      const line = effect.value;
      next =
        line !== null && line >= 1 && line <= tr.state.doc.lines
          ? Decoration.set([executionLine.range(tr.state.doc.line(line).from)])
          : Decoration.none;
    }
    return next;
  },
  provide: (field) => EditorView.decorations.from(field),
});

/** 1-based line of the paused program in this document, or null. */
export function executionLineNumber(state: EditorState): number | null {
  const cursor = state.field(executionLineField).iter();
  return cursor.value ? state.doc.lineAt(cursor.from).number : null;
}

/** 1-based line numbers of the breakpoints, ascending (a line holds at most one). */
export function breakpointLines(state: EditorState): number[] {
  const lines = new Set<number>();
  const cursor = state.field(breakpointsField).iter();
  for (; cursor.value; cursor.next()) lines.add(state.doc.lineAt(cursor.from).number);
  return [...lines].sort((a, b) => a - b);
}

function toggleAt(view: EditorView, position: number): boolean {
  view.dispatch({ effects: toggleBreakpointEffect.of(view.state.doc.lineAt(position).from) });
  return true;
}

/** F9 on the current line. */
export const breakpointKeyBindings: readonly KeyBinding[] = [
  { key: "F9", run: (view) => toggleAt(view, view.state.selection.main.head) },
];

/** The breakpoint gutter: a click toggles the line's breakpoint. */
export function hiloBreakpoints(): Extension {
  return [
    breakpointsField,
    executionLineField,
    EditorView.baseTheme({
      ".cm-hilo-execution-line": { backgroundColor: "rgba(255, 200, 0, 0.14)" },
      ".cm-hilo-execution-marker": {
        display: "inline-block",
        width: "0",
        height: "0",
        borderTop: "5px solid transparent",
        borderBottom: "5px solid transparent",
        borderLeft: "8px solid #e2b33c",
      },
      ".cm-hilo-breakpoint-gutter .cm-gutterElement": { cursor: "pointer", width: "12px" },
      ".cm-hilo-breakpoint": {
        display: "inline-block",
        width: "8px",
        height: "8px",
        borderRadius: "50%",
        background: "#e51400",
      },
      ".cm-hilo-breakpoint-gutter .cm-gutterElement:hover .cm-hilo-breakpoint": {
        opacity: "0.8",
      },
    }),
    gutter({
      class: "cm-hilo-breakpoint-gutter",
      markers: (view) => {
        const line = executionLineNumber(view.state);
        const breakpoints = view.state.field(breakpointsField);
        if (line === null) return breakpoints;
        const from = view.state.doc.line(line).from;
        // The arrow takes the place of a breakpoint dot on the paused line.
        return breakpoints.update({
          filter: (start) => start !== from,
          add: [executionMarker.range(from)],
        });
      },
      initialSpacer: () => marker,
      domEventHandlers: {
        mousedown: (view, line) => toggleAt(view, line.from),
      },
    }),
  ];
}
