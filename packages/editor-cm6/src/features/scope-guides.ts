import { matchBrackets } from "@codemirror/language";
import { type EditorState, type Extension, type Text, countColumn } from "@codemirror/state";
import { RectangleMarker, type ViewUpdate, layer } from "@codemirror/view";
import { rowVertical } from "../core/line-geometry.js";
import { detectIndentSize, indentGuideColumns } from "./indent-guide-columns.js";

/** Indentation scope guides drawn as a CodeMirror layer; the active scope is highlighted. */

const columnsCache = new WeakMap<Text, { tabSize: number; columns: number[][] }>();

function bracketScope(state: EditorState) {
  const { from, to, head, empty } = state.selection.main;
  if (!empty && to - from !== 1) return;
  const pos = empty ? head : to;
  const match =
    matchBrackets(state, pos, -1) ?? (pos > 0 ? matchBrackets(state, pos - 1, 1) : null);
  if (!match?.matched || !match.end) return;

  const open = Math.min(match.start.from, match.end.from);
  const close = Math.max(match.start.from, match.end.from);
  const opener = state.sliceDoc(open, open + 1);
  if (
    (opener !== "{" || state.sliceDoc(close, close + 1) !== "}") &&
    (opener !== "[" || state.sliceDoc(close, close + 1) !== "]")
  )
    return;

  const first = state.doc.lineAt(open);
  const last = state.doc.lineAt(close);
  const indent = state.sliceDoc(last.from, close);
  if (last.number <= first.number + 1 || indent.trim()) return;
  return { first: first.number, last: last.number, col: countColumn(indent, state.tabSize) };
}

function guideColumns(doc: Text, tabSize: number): number[][] {
  const cached = columnsCache.get(doc);
  if (cached?.tabSize === tabSize) return cached.columns;
  const lines = doc.toString().split("\n");
  // The guide step follows the file's own indentation (3 spaces in a LICENSE, 2 in this code);
  // tab-indented lines still count `tabSize` columns per tab.
  const columns = indentGuideColumns(lines, detectIndentSize(lines), tabSize);
  columnsCache.set(doc, { tabSize, columns });
  return columns;
}

export function scopeGuides(): Extension {
  return layer({
    above: true,
    class: "cm-scopeGuideLayer",
    update(update: ViewUpdate) {
      return (
        update.docChanged || update.viewportChanged || update.geometryChanged || update.selectionSet
      );
    },
    markers(view) {
      const tabSize = view.state.tabSize;
      const charW = view.defaultCharacterWidth;
      if (tabSize < 1 || charW < 1) return [];

      const rect = view.scrollDOM.getBoundingClientRect();
      const base = {
        left: rect.left - view.scrollDOM.scrollLeft * view.scaleX,
        top: rect.top - view.scrollDOM.scrollTop * view.scaleY,
      };
      const cursorLine = view.state.doc.lineAt(view.state.selection.main.head).number;
      const columns = guideColumns(view.state.doc, tabSize);
      const scope = bracketScope(view.state);
      const activeCol = columns[cursorLine - 1]?.at(-1) ?? -1;
      const cursorCoords = view.coordsAtPos(view.state.doc.line(cursorLine).from);
      const cursorY = cursorCoords
        ? (cursorCoords.top + cursorCoords.bottom) / 2 - base.top
        : Number.NEGATIVE_INFINITY;

      type Run = { col: number; left: number; top: number; bottom: number; active: boolean };
      const open = new Map<number, Run>();
      const done: Run[] = [];

      const flushUnused = (keep: Set<number>) => {
        for (const [col, run] of open) {
          if (keep.has(col)) continue;
          done.push(run);
          open.delete(col);
        }
      };

      for (const { from, to } of view.visibleRanges) {
        let pos = from;
        while (pos <= to) {
          const line = view.state.doc.lineAt(pos);
          const block = view.lineBlockAt(line.from);
          if (block.from !== line.from) {
            pos = line.to + 1;
            continue;
          }
          const indentColumns = columns[line.number - 1] ?? [];
          const insideScope = scope && line.number > scope.first && line.number < scope.last;
          const lineColumns =
            insideScope && !indentColumns.includes(scope.col)
              ? [...indentColumns, scope.col]
              : indentColumns;
          const start = view.coordsAtPos(line.from, 1) ?? view.coordsAtPos(line.from, -1);
          const keep = new Set<number>();

          if (start && lineColumns.length) {
            const v = rowVertical(view, line.from, start.top, start.bottom);
            const top = v.top - base.top;
            const bottom = v.bottom - base.top;
            const lineLeft = start.left - base.left;

            for (const col of lineColumns) {
              keep.add(col);
              const left = lineLeft + col * charW + (col === 0 ? 1 : 0);
              const run = open.get(col);
              const active = scope
                ? Boolean(insideScope && col === scope.col)
                : col === activeCol && cursorY >= top && cursorY < bottom;
              if (
                run &&
                (!scope || run.active === active) &&
                Math.abs(run.left - left) < 1 &&
                top <= run.bottom + 2
              ) {
                run.bottom = Math.max(run.bottom, bottom);
                run.active ||= active;
              } else {
                if (run) done.push(run);
                open.set(col, {
                  col,
                  left,
                  top,
                  bottom,
                  active,
                });
              }
            }
          }

          flushUnused(keep);
          pos = line.to + 1;
        }
      }
      for (const run of open.values()) done.push(run);

      return done.map(
        (run) =>
          new RectangleMarker(
            run.active ? "cm-scopeGuide cm-scopeGuide-active" : "cm-scopeGuide",
            run.left,
            run.top,
            1,
            Math.max(1, run.bottom - run.top),
          ),
      );
    },
  });
}
