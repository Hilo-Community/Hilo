import { fileTreeIconColor, fileTreeIconSvg } from "../../theme/file-tree-icons.js";
import { UI_STRINGS, uiText } from "../../ui/ui-strings.js";
import { type DiffLine, diffLines } from "../diff/diff.js";
import type { ToolCard } from "../store.js";
import { diffView } from "../tools/tool-card-view.js";
import { displayToolKind, isProposalEcho, toolDiffs } from "../tools/tool-presentation.js";

type DiffPreview = {
  lines: DiffLine[];
  oldText: string;
  newText: string;
  added: number;
  removed: number;
};
const previews = new WeakMap<object, DiffPreview>();

export interface FileChange {
  path: string;
  added: number;
  removed: number;
  preview?: DiffPreview;
}

/** The files a turn's edits touched, once each, with the lines added and removed where known. */
export function fileChanges(tools: readonly ToolCard[]): FileChange[] {
  const files = new Map<string, FileChange>();
  for (const tool of tools) {
    if (isProposalEcho(tool)) continue;
    const kind = displayToolKind(tool);
    if (kind !== "edit" && kind !== "delete") continue;
    if (tool.status === "failed" || tool.status === "denied") continue;
    if (tool.status !== "done" && !tool.edit) continue;
    const diffs = toolDiffs(tool);
    const path = tool.locations[0]?.path;
    if (!diffs.length && path && !files.has(path)) {
      files.set(path, { path, added: 0, removed: 0 });
    }
    for (const file of diffs) {
      const key = tool.diffs?.length ? file : (tool.edit ?? file);
      let preview = previews.get(key);
      if (!preview) {
        const { oldText, newText } = file;
        const lines = diffLines(oldText, newText);
        preview = {
          lines,
          oldText,
          newText,
          added: lines.filter((line) => line.kind === "+").length,
          removed: lines.filter((line) => line.kind === "-").length,
        };
        previews.set(key, preview);
      }
      files.set(file.path, {
        path: file.path,
        added: preview.added,
        removed: preview.removed,
        preview,
      });
    }
  }
  return [...files.values()];
}

/** Changed files and their read-only diffs at the end of a turn. */
export class ChangesView {
  private readonly element: HTMLElement;
  private readonly title: HTMLElement;
  private readonly review: HTMLButtonElement;
  private readonly list: HTMLElement;
  private shown: readonly FileChange[] = [];
  private readonly openFiles = new Set<string>();
  constructor(private readonly doc: Document) {
    this.element = doc.createElement("section");
    this.element.className = "hilo-agent-card hilo-agent-changes";
    const header = doc.createElement("div");
    header.className = "hilo-agent-changes-header";
    this.title = doc.createElement("span");
    this.review = doc.createElement("button");
    this.review.type = "button";
    this.review.className = "hilo-agent-review";
    this.review.textContent = UI_STRINGS.agent.reviewChanges;
    this.list = doc.createElement("div");
    header.append(this.title, this.review);
    this.element.append(header, this.list);
  }
  refreshReviewAction(hasPendingReview: (changes: readonly FileChange[]) => boolean): void {
    const label = hasPendingReview(this.shown)
      ? UI_STRINGS.agent.reviewChanges
      : UI_STRINGS.agent.viewDiff;
    if (this.review.textContent !== label) this.review.textContent = label;
  }

  update(
    changes: FileChange[],
    openLocation: (path: string, line: number) => void,
    openReview?: (changes: readonly FileChange[]) => boolean,
    hasPendingReview?: (changes: readonly FileChange[]) => boolean,
  ): HTMLElement {
    if (
      this.shown.length === changes.length &&
      changes.every((change, index) => {
        const previous = this.shown[index];
        return previous?.path === change.path && previous.preview === change.preview;
      })
    )
      return this.element;
    this.shown = changes;
    if (hasPendingReview) this.refreshReviewAction(hasPendingReview);
    const previewToggles: ((expanded: boolean) => void)[] = [];
    const counts = (a: number, r: number) => {
      const wrap = this.doc.createElement("span");
      wrap.className = "hilo-agent-card-extra";
      if (a || r) {
        const plus = this.doc.createElement("span");
        plus.className = "hilo-agent-diff-added";
        plus.textContent = `+${a}`;
        const minus = this.doc.createElement("span");
        minus.className = "hilo-agent-diff-removed";
        minus.textContent = `−${r}`;
        wrap.append(plus, minus);
      }
      return wrap;
    };
    const rows = changes.map((change) => {
      const row = this.doc.createElement("section");
      row.className = "hilo-agent-change-row";
      const header = this.doc.createElement("div");
      header.className = "hilo-agent-change-header";
      const toggle = this.doc.createElement("button");
      toggle.type = "button";
      toggle.className = "hilo-agent-change-file";
      const slash = change.path.lastIndexOf("/");
      const filename = change.path.slice(slash + 1);
      const icon = this.doc.createElement("span");
      icon.className = `explorer-icon ${fileTreeIconColor(filename)}`;
      icon.innerHTML = fileTreeIconSvg(filename);
      icon.setAttribute("aria-hidden", "true");
      const name = this.doc.createElement("span");
      name.className = "hilo-agent-change-name";
      name.textContent = filename;
      toggle.title = change.path;
      toggle.append(icon, name, counts(change.added, change.removed));
      header.append(toggle);
      row.append(header);
      const open = () => openLocation(change.path, 1);
      const preview = change.preview;
      if (!preview) {
        toggle.addEventListener("click", open);
        return row;
      }

      const openButton = this.doc.createElement("button");
      openButton.type = "button";
      openButton.className = "hilo-agent-change-open";
      openButton.textContent = "↗";
      openButton.title = `Open ${change.path} in editor`;
      openButton.setAttribute("aria-label", openButton.title);
      openButton.addEventListener("click", open);
      header.append(openButton);
      const update = (expanded: boolean) => {
        toggle.setAttribute("aria-expanded", String(expanded));
        if (expanded) {
          this.openFiles.add(change.path);
          row.append(diffView(this.doc, preview.lines, change.path, preview, true));
        } else {
          this.openFiles.delete(change.path);
          row.querySelector(".hilo-agent-diff")?.remove();
        }
      };
      previewToggles.push((expanded) => {
        if (expanded !== this.openFiles.has(change.path)) update(expanded);
      });
      toggle.addEventListener("click", () => {
        update(!this.openFiles.has(change.path));
        syncReview();
      });
      update(this.openFiles.has(change.path));
      return row;
    });
    const allOpen = () =>
      changes.every((change) => !change.preview || this.openFiles.has(change.path));
    const syncReview = () => {
      if (previewToggles.length) this.review.setAttribute("aria-expanded", String(allOpen()));
      else this.review.removeAttribute("aria-expanded");
    };
    this.review.onclick = () => {
      if (openReview?.(changes)) return;
      const first = changes[0];
      if (!previewToggles.length) {
        if (first) openLocation(first.path, 1);
        return;
      }
      const expanded = !allOpen();
      for (const toggle of previewToggles) toggle(expanded);
      syncReview();
    };
    this.title.textContent = uiText.filesChanged(changes.length);
    this.list.replaceChildren(...rows);
    syncReview();
    return this.element;
  }
}
