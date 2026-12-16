import { type CodePart, highlightedDiffSource } from "../agent/diff/diff-highlighting.js";
import { type DiffLine, diffLines } from "../agent/diff/diff.js";
import { JUDGE_STRINGS } from "./strings.js";

/** One file of a review as the reader compares it: the text it replaces and the proposed text. */
export interface ReviewDiffSource {
  readonly path: string;
  readonly oldText: string;
  readonly newText: string;
}

/** A row of the diff the reader can comment on: its line number in the revision it shows. */
export interface ReviewDiffLine {
  readonly kind: " " | "+" | "-";
  readonly line: number;
  readonly text: string;
}

export interface ReviewDiffOptions {
  /** Adds a "+" to each row; called with the row (to open a composer after it) and its line. */
  readonly onLineAction?: (row: HTMLElement, line: ReviewDiffLine) => void;
  readonly lineActionLabel?: (line: number) => string;
}

export interface ReviewDiffStats {
  readonly added: number;
  readonly removed: number;
}

export function reviewDiffStats(lines: readonly DiffLine[]): ReviewDiffStats {
  let added = 0;
  let removed = 0;
  for (const line of lines) {
    if (line.kind === "+") added += 1;
    else if (line.kind === "-") removed += 1;
  }
  return { added, removed };
}

const ICON_ADD =
  '<svg viewBox="0 0 12 12" width="12" height="12" aria-hidden="true"><path d="M6 2.5v7M2.5 6h7" fill="none" stroke="currentColor" stroke-width="1.2" stroke-linecap="round"/></svg>';
const CHEVRON_UP =
  '<svg viewBox="0 0 16 16" width="12" height="12" aria-hidden="true"><path d="M4 10l4-4 4 4" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/></svg>';
const CHEVRON_DOWN =
  '<svg viewBox="0 0 16 16" width="12" height="12" aria-hidden="true"><path d="M4 6l4 4 4-4" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/></svg>';

/**
 * A read-only unified diff of one file, drawn as plain DOM (no editor): the old and the new line
 * number side by side, removed and added rows washed red and green, and each run of unchanged
 * lines folded into a row that shows it on click. Text is set as text, never as markup.
 */
export function renderReviewDiff(
  doc: Document,
  source: ReviewDiffSource,
  options: ReviewDiffOptions = {},
): {
  readonly element: HTMLElement;
  readonly stats: ReviewDiffStats;
} {
  const lines = diffLines(source.oldText, source.newText);
  const stats = reviewDiffStats(lines);
  const body = doc.createElement("div");
  body.className = "hilo-judge-diff-body";
  body.setAttribute("role", "group");
  body.setAttribute("aria-label", JUDGE_STRINGS.diffOf(source.path));
  const oldLines = source.oldText === "" ? [] : source.oldText.split("\n");
  const newLines = source.newText === "" ? [] : source.newText.split("\n");
  const digits = String(Math.max(oldLines.length, newLines.length, 1)).length;
  body.style.setProperty("--diff-digits", String(Math.max(digits, 2)));
  if (lines.length === 0) {
    const empty = doc.createElement("p");
    empty.className = "hilo-judge-diff-empty";
    empty.textContent = JUDGE_STRINGS.noChange;
    body.append(empty);
    return { element: body, stats };
  }

  // Each revision is parsed alone: removed text cannot change the grammar of the new one.
  let before: CodePart[][] | null = null;
  let after: CodePart[][] | null = null;
  const parts = (kind: " " | "+" | "-", oldNo: number, newNo: number) => {
    if (kind === "-") {
      before ??= highlightedDiffSource(source.oldText, source.path);
      return before[oldNo - 1];
    }
    after ??= highlightedDiffSource(source.newText, source.path);
    return after[newNo - 1];
  };

  const row = (kind: " " | "+" | "-", text: string, oldNo: number, newNo: number) => {
    const line = doc.createElement("div");
    line.className = "hilo-judge-diff-row";
    line.dataset.kind = kind;
    const number = (value: string) => {
      const cell = doc.createElement("span");
      cell.className = "hilo-judge-diff-num";
      const digits = doc.createElement("span");
      digits.setAttribute("aria-hidden", "true");
      digits.textContent = value;
      cell.append(digits);
      return cell;
    };
    const code = doc.createElement("span");
    code.className = "hilo-judge-diff-code";
    const tokens = parts(kind, oldNo, newNo);
    if (tokens?.length) {
      for (const token of tokens) {
        const span = doc.createElement("span");
        if (token.classes) span.className = token.classes;
        span.textContent = token.text;
        code.append(span);
      }
    } else {
      code.textContent = text;
    }
    const oldCell = number(kind === "+" ? "" : String(oldNo));
    line.append(oldCell, number(kind === "-" ? "" : String(newNo)), code);
    const onLineAction = options.onLineAction;
    if (onLineAction) {
      const target: ReviewDiffLine = { kind, line: kind === "-" ? oldNo : newNo, text };
      const add = doc.createElement("button");
      add.type = "button";
      add.className = "hilo-judge-diff-add";
      add.innerHTML = ICON_ADD;
      const label = options.lineActionLabel?.(target.line) ?? `Line ${target.line}`;
      add.setAttribute("aria-label", label);
      add.title = label;
      add.addEventListener("click", () => onLineAction(line, target));
      // In the pinned number column, so it stays in reach when the code is scrolled sideways.
      oldCell.prepend(add);
    }
    return line;
  };

  let oldNo = 1;
  let newNo = 1;
  lines.forEach((line, index) => {
    if (line.kind !== "…") {
      body.append(row(line.kind, line.text, oldNo, newNo));
      if (line.kind !== "+") oldNo += 1;
      if (line.kind !== "-") newNo += 1;
      return;
    }
    const firstOld = oldNo;
    const firstNew = newNo;
    const skipped = line.skipped;
    const position = index === 0 ? "start" : index === lines.length - 1 ? "end" : "middle";
    const gap = doc.createElement("button");
    gap.type = "button";
    gap.className = "hilo-judge-diff-gap";
    gap.dataset.position = position;
    gap.setAttribute("aria-expanded", "false");
    gap.innerHTML = position === "end" ? CHEVRON_DOWN : CHEVRON_UP;
    const label = doc.createElement("span");
    label.textContent =
      position === "end" ? JUDGE_STRINGS.showMoreLines : JUDGE_STRINGS.unchangedLines(skipped);
    gap.append(label);
    gap.addEventListener("click", () => {
      const fragment = doc.createDocumentFragment();
      for (let i = 0; i < skipped; i += 1) {
        fragment.append(row(" ", newLines[firstNew + i - 1] ?? "", firstOld + i, firstNew + i));
      }
      gap.replaceWith(fragment);
    });
    body.append(gap);
    oldNo += skipped;
    newNo += skipped;
  });
  return { element: body, stats };
}
