import { fileTreeIconColor, fileTreeIconSvg } from "../theme/file-tree-icons.js";
import { TOOL_CHEVRON_ICON } from "../theme/icons.js";
import { uiText } from "../ui/ui-strings.js";
import { type DiffLine, diffLines } from "./diff.js";
import type { ToolCard } from "./store.js";
import { CardView, diffView } from "./tool-card-view.js";

type DiffPreview = { lines: DiffLine[]; oldText: string; newText: string };
const previews = new WeakMap<NonNullable<ToolCard["edit"]>, DiffPreview>();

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
    if (tool.kind !== "edit" && tool.kind !== "delete") continue;
    if (tool.status === "failed" || tool.status === "denied") continue;
    const path = tool.edit?.path ?? tool.locations[0]?.path;
    if (!path) continue;
    const change = files.get(path) ?? { path, added: 0, removed: 0 };
    if (tool.edit) {
      let preview = previews.get(tool.edit);
      if (!preview) {
        const { oldText, newText } = tool.edit;
        preview = { lines: diffLines(oldText, newText), oldText, newText };
        previews.set(tool.edit, preview);
      }
      const { lines } = preview;
      change.added = lines.filter((line) => line.kind === "+").length;
      change.removed = lines.filter((line) => line.kind === "-").length;
      change.preview = preview;
    }
    files.set(path, change);
  }
  return [...files.values()];
}

/** "3 files changed +20 −5": the summary at the end of a turn that edited several files. */
export class ChangesView {
  readonly card: CardView;
  private shown: readonly FileChange[] = [];
  private readonly openFiles = new Set<string>();
  constructor(private readonly doc: Document) {
    this.card = new CardView(doc);
    this.card.element.classList.add("hilo-agent-changes");
    this.card.element.dataset.variant = "diff";
  }
  update(changes: FileChange[], openLocation: (path: string, line: number) => void): HTMLElement {
    if (
      this.shown.length === changes.length &&
      changes.every((change, index) => {
        const previous = this.shown[index];
        return previous?.path === change.path && previous.preview === change.preview;
      })
    )
      return this.card.element;
    this.shown = changes;
    const added = changes.reduce((sum, change) => sum + change.added, 0);
    const removed = changes.reduce((sum, change) => sum + change.removed, 0);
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
    this.card.extra.replaceChildren(...counts(added, removed).children);
    const rows = changes.map((change) => {
      const row = this.doc.createElement("section");
      row.className = "hilo-agent-change-row";
      const header = this.doc.createElement("div");
      header.className = "hilo-agent-change-header";
      const toggle = this.doc.createElement("button");
      toggle.type = "button";
      toggle.className = "hilo-agent-change-file";
      const chevron = this.doc.createElement("span");
      chevron.className = "hilo-agent-change-chevron";
      chevron.innerHTML = TOOL_CHEVRON_ICON;
      chevron.setAttribute("aria-hidden", "true");
      const slash = change.path.lastIndexOf("/");
      const filename = change.path.slice(slash + 1);
      const icon = this.doc.createElement("span");
      icon.className = `explorer-icon ${fileTreeIconColor(filename)}`;
      icon.innerHTML = fileTreeIconSvg(filename);
      icon.setAttribute("aria-hidden", "true");
      const name = this.doc.createElement("span");
      name.className = "hilo-agent-change-name";
      name.textContent = filename;
      const folder = this.doc.createElement("span");
      folder.className = "hilo-agent-change-path";
      folder.textContent = slash < 0 ? "" : change.path.slice(0, slash);
      toggle.title = change.path;
      if (change.preview) toggle.append(chevron);
      toggle.append(icon, name, folder, counts(change.added, change.removed));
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
      toggle.addEventListener("click", () => update(!this.openFiles.has(change.path)));
      update(this.openFiles.has(change.path));
      return row;
    });
    this.card.body.replaceChildren(...rows);
    this.card.update("edit", "done", uiText.filesChanged(changes.length), "", true, false);
    return this.card.element;
  }
}
