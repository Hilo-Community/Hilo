import { HILO_STATE_VISUAL_TOKENS, type HiloStateVisualTokens } from "@hilo/editor-cm6";
import { baseName } from "../agent/tools/tool-presentation.js";
import { type ThinScrollbar, attachThinScrollbar } from "../ui/thin-scrollbar.js";
import { renderReviewDiff } from "./diff-view.js";
import { JUDGE_STRINGS } from "./strings.js";
import type { AcceptResponse, JudgeReview } from "./types.js";

export type AcceptOutcome = AcceptResponse | { readonly type: "moved" };

/** A note the user left on one line of a change. */
export interface LineNote {
  readonly path: string;
  readonly line: number;
  /** The text of that line. */
  readonly code: string;
  readonly text: string;
}

export interface ReviewPanelActions {
  /** Applies one file of a change (the Host plans it, the editor dispatches it). */
  accept(path: string, review: JudgeReview): Promise<AcceptOutcome>;
  reject(review: JudgeReview): Promise<void>;
  /** `✕` on one file: nothing of it is applied. */
  rejectFile(path: string, review: JudgeReview): Promise<void>;
  /**
   * Attaches a note on one line to the next chat message. Returns how to take it back; throws
   * when there is no chat to attach it to. `detached` runs when the note leaves the message
   * (sent, or removed from the chat).
   */
  comment(
    note: LineNote,
    review: JudgeReview,
    detached: () => void,
    reveal: () => void,
  ): () => void;
  close(): void;
  /** The files still to review, or the one selected, changed (the file tree marks them). */
  fileChanged?(): void;
  /** Shows the file in the editor, outside the review. */
  openFile?(path: string): void;
  /** The name of the chat that originated a proposed change. */
  chatTitle?(chatId: string): string | undefined;
}

const ICON_CHEVRON =
  '<svg viewBox="0 0 16 16" width="16" height="16" aria-hidden="true"><path d="M4 6l4 4 4-4" fill="none" stroke="currentColor" stroke-width="1.1" stroke-linecap="round" stroke-linejoin="round"/></svg>';
const ICON_ACCEPT =
  '<svg viewBox="0 0 16 16" width="16" height="16" aria-hidden="true"><path class="hilo-judge-check" d="M3.5 8.3l3 3 6-6.6" fill="none" stroke="currentColor" stroke-width="1.2" stroke-linecap="round" stroke-linejoin="round"/></svg>';
const ICON_REJECT =
  '<svg viewBox="0 0 16 16" width="16" height="16" aria-hidden="true"><path d="M4.5 4.5l7 7M11.5 4.5l-7 7" fill="none" stroke="currentColor" stroke-width="1.1" stroke-linecap="round"/></svg>';
const ICON_SEND =
  '<svg viewBox="0 0 16 16" width="16" height="16" aria-hidden="true"><path d="M8 12.5v-9M4 7.5l4-4 4 4" fill="none" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round"/></svg>';
const ICON_OPEN =
  '<svg viewBox="0 0 16 16" width="16" height="16" aria-hidden="true"><path d="M3.5 12.5l9-9M5.5 3.5h7v7" fill="none" stroke="currentColor" stroke-width="1.1" stroke-linecap="round" stroke-linejoin="round"/></svg>';
const ICON_ALERT =
  '<svg xmlns="http://www.w3.org/2000/svg" width="1em" height="1em" viewBox="0 0 24 24" aria-hidden="true"><path d="M0 0h24v24H0z" fill="none"/><path fill="currentColor" fill-rule="evenodd" d="M12 1C5.925 1 1 5.925 1 12s4.925 11 11 11s11-4.925 11-11S18.075 1 12 1m1 6a1 1 0 1 0-2 0v6a1 1 0 1 0 2 0zm0 9.5a1 1 0 1 0-2 0v.5a1 1 0 1 0 2 0z" clip-rule="evenodd"/></svg>';

type Conflict = Extract<AcceptResponse, { type: "conflict" }>;

interface FileSection {
  readonly key: string;
  readonly reviewId: string;
  readonly path: string;
  readonly element: HTMLElement;
  readonly toggle: HTMLButtonElement;
  readonly source: HTMLElement;
  readonly stats: HTMLElement;
  readonly accept: HTMLButtonElement;
  readonly acceptBatch: HTMLButtonElement;
  readonly reject: HTMLButtonElement;
  readonly open: HTMLButtonElement;
  readonly viewport: HTMLElement;
  body: HTMLElement;
  scrollbar?: ThinScrollbar;
  state: "pending" | "accepted" | "conflict" | "rejected";
  conflict?: Conflict;
}

const sectionKey = (reviewId: string, path: string) => `${reviewId}\u0000${path}`;

/** The Host's code for "nothing could verify this": a note, never an error of the code. */
export const UNCHECKED_CODE = "unchecked";

/**
 * Why a file of a change could not reach `🟢` (no checker for its language, a missing tool, a
 * syntax-only check), deduplicated. Notes about no file in particular go with the first file.
 */
export function uncheckedNotes(review: JudgeReview, path: string): string[] {
  const first = review.files[0]?.path;
  const notes = review.diagnostics
    .filter((item) => item.code === UNCHECKED_CODE)
    .filter((item) => item.filePath === path || (item.filePath === "" && path === first))
    .map((item) => item.message.trim())
    .filter((message) => message !== "");
  return [...new Set(notes)];
}

/**
 * The pending judged changes (`LOT-015`), however many the agents sent: every file of every
 * change stacked as a read-only diff (outside the editor, which the review never touches). Each
 * file has its own `✕` (reject) and `○` (accept); the "+" of a line asks the agent to change it.
 */
export class JudgeReviewPanel {
  readonly element: HTMLElement;
  /** The files still to review, by path, with their dominant change (the file tree marks them). */
  readonly fileChanges = new Map<string, "added" | "removed">();
  private readonly reviewsById = new Map<string, JudgeReview>();
  /** In display order: the reviews in arrival order, each review's files in its own order. */
  private readonly sections = new Map<string, FileSection>();
  private readonly groups = new Map<string, HTMLElement>();
  private readonly list: HTMLElement;
  private readonly conflictNotice: HTMLElement;
  private readonly status: HTMLElement;
  /** The note being written on one line, if any. */
  private composer: HTMLFormElement | null = null;
  private selected = "";
  private busy = false;

  constructor(
    private readonly doc: Document,
    review: JudgeReview,
    private readonly actions: ReviewPanelActions,
    activePath?: string,
  ) {
    this.element = doc.createElement("section");
    this.element.className = "hilo-judge-review";
    this.element.setAttribute("aria-label", JUDGE_STRINGS.panel);

    this.conflictNotice = this.el("p", "hilo-judge-conflict", JUDGE_STRINGS.conflict);
    this.conflictNotice.hidden = true;
    applyStateColors(this.conflictNotice, HILO_STATE_VISUAL_TOKENS.StaleOrange.dark);
    this.conflictNotice.setAttribute("role", "alert");
    this.list = this.el("div", "hilo-judge-files");
    this.list.setAttribute("aria-label", JUDGE_STRINGS.files);
    this.element.append(this.conflictNotice, this.list);

    this.status = this.el("p", "hilo-judge-status");
    this.status.setAttribute("role", "status");
    this.element.append(this.status);

    this.addReview(review);
    if (activePath) this.markSelected(this.firstPending(activePath)?.path ?? this.selected);
  }

  /** The first change shown (the oldest still pending). */
  get review(): JudgeReview {
    const first = this.reviewsById.values().next().value;
    if (!first) throw new Error("The review panel holds no change");
    return first;
  }

  get reviews(): readonly JudgeReview[] {
    return [...this.reviewsById.values()];
  }

  get isEmpty(): boolean {
    return this.reviewsById.size === 0;
  }

  get selectedPath(): string {
    return this.selected;
  }

  /** Adds a change, or redraws it in place when the Host sends a newer version of it. */
  addReview(review: JudgeReview): void {
    let next = this.removeSections(review.reviewId);
    const group = this.group(review.chatId ?? "");
    if (next && next.parentElement !== group) next = null;
    this.reviewsById.set(review.reviewId, review);
    for (const file of review.files) {
      const section = this.fileSection(review, file.path);
      this.sections.set(section.key, section);
      group.insertBefore(section.element, next);
    }
    this.refreshChanges();
    if (!this.selected || !this.fileChanges.has(this.selected)) {
      this.markSelected(this.firstPending()?.path ?? "");
    }
    this.render();
  }

  /** Drops a change the Host closed (accepted in full, rejected, or replaced). */
  removeReview(reviewId: string): void {
    if (!this.reviewsById.delete(reviewId)) return;
    this.removeSections(reviewId);
    this.refreshChanges();
    if (!this.fileChanges.has(this.selected)) this.markSelected(this.firstPending()?.path ?? "");
    this.render();
  }

  /** The section of a file, as shown (for the tree and the tests). */
  fileElement(path: string): HTMLElement | null {
    return this.firstPending(path)?.element ?? this.find(path)?.element ?? null;
  }

  hasPendingFile(path: string, reviewId: string): boolean {
    const section = this.sections.get(sectionKey(reviewId, path));
    return section !== undefined && section.state !== "accepted";
  }

  /** Brings a file of the review into view. False when the file has nothing left to review. */
  selectFile(path: string, reviewId?: string): boolean {
    const section = this.firstPending(path, reviewId);
    if (!section) return false;
    this.setExpanded(section, true);
    this.markSelected(path);
    this.actions.fileChanged?.();
    section.element.scrollIntoView?.({ block: "start" });
    return true;
  }

  destroy(): void {
    for (const section of this.sections.values()) section.scrollbar?.destroy();
    this.element.remove();
  }

  /** Removes a change's sections; returns the element that followed them (to insert before). */
  private removeSections(reviewId: string): Element | null {
    const owned = [...this.sections.values()].filter((s) => s.reviewId === reviewId);
    const next = owned.at(-1)?.element.nextElementSibling ?? null;
    for (const section of owned) {
      section.scrollbar?.destroy();
      section.element.remove();
      this.sections.delete(section.key);
    }
    return next;
  }

  /** The group of a chat's changes ("" outside a chat), created at the end of the list. */
  private group(chatId: string): HTMLElement {
    const existing = this.groups.get(chatId);
    if (existing) return existing;
    const element = this.el("section", "hilo-judge-group");
    element.dataset.chatId = chatId;
    this.list.append(element);
    this.groups.set(chatId, element);
    return element;
  }

  private overlapWarnings(section: FileSection, review: JudgeReview): string[] {
    const own = review.symbolAnchors?.[section.path];
    if (!Array.isArray(own) || section.state !== "pending") return [];
    const names = new Set(own);
    const warnings: string[] = [];
    for (const other of this.reviewsById.values()) {
      if (
        other.workspaceRoot !== review.workspaceRoot ||
        other.reviewId === review.reviewId ||
        (review.chatId && review.chatId === other.chatId)
      )
        continue;
      const anchors = other.symbolAnchors?.[section.path];
      if (
        !Array.isArray(anchors) ||
        this.sections.get(sectionKey(other.reviewId, section.path))?.state !== "pending"
      )
        continue;
      const peer =
        (other.chatId && (this.actions.chatTitle?.(other.chatId) || other.chatId)) ||
        other.reviewId;
      const shared = anchors.filter((name) => name && names.has(name));
      if (shared.length) warnings.push(`⚠ AST conflict with ${peer} (${shared.join(", ")})`);
      else if (names.has("") || anchors.includes(""))
        warnings.push(`⚠ Possible file overlap with ${peer}`);
    }
    return warnings;
  }

  /** Drops empty groups and updates the chat name shown alongside each file. */
  private refreshGroups(): void {
    for (const [chatId, group] of this.groups) {
      if (group.childElementCount) continue;
      group.remove();
      this.groups.delete(chatId);
    }
    for (const section of this.sections.values()) {
      const review = this.reviewsById.get(section.reviewId);
      const chatTitle = review?.chatId ? this.actions.chatTitle?.(review.chatId) : undefined;
      const title = review?.terminalPatch ? JUDGE_STRINGS.terminalPatch : chatTitle;
      const labels = title ? [title] : [];
      if (review?.verdict === "StaleOrange") labels.push("⟳ Needs revalidation");
      if (review) labels.push(...this.overlapWarnings(section, review));
      const suffix = labels.length ? ` · ${labels.join(" · ")}` : "";
      section.source.textContent = suffix;
      section.source.hidden = !suffix;
      section.toggle.title = section.path + suffix;
      section.toggle.setAttribute("aria-label", JUDGE_STRINGS.toggleFile(section.path) + suffix);
    }
  }

  private find(path: string): FileSection | undefined {
    return [...this.sections.values()].find((s) => s.path === path);
  }

  private firstPending(path?: string, reviewId?: string): FileSection | undefined {
    return [...this.sections.values()].find(
      (s) =>
        s.state !== "accepted" &&
        (path === undefined || s.path === path) &&
        (reviewId === undefined || s.reviewId === reviewId),
    );
  }

  private markSelected(path: string): void {
    this.selected = path;
    for (const section of this.sections.values()) {
      section.element.dataset.selected = String(section.path === path);
    }
  }

  /** Recomputes the files still to review; shared lines cancel out, so line counts decide. */
  private refreshChanges(): void {
    this.fileChanges.clear();
    const lines = (text: string) => (text ? text.replace(/\r?\n$/, "").split(/\r?\n/).length : 0);
    for (const section of this.sections.values()) {
      if (section.state === "accepted") continue;
      const file = this.reviewsById
        .get(section.reviewId)
        ?.files.find((entry) => entry.path === section.path);
      if (!file) continue;
      this.fileChanges.set(
        section.path,
        lines(file.proposed_text) >= lines(file.base_text) ? "added" : "removed",
      );
    }
  }

  private fileSection(review: JudgeReview, path: string): FileSection {
    const element = this.el("section", "hilo-judge-file");
    element.dataset.path = path;
    element.dataset.reviewId = review.reviewId;
    element.dataset.state = "pending";
    element.dataset.selected = String(path === this.selected);
    const header = this.el("div", "hilo-judge-file-header");
    const toggle = this.button("hilo-judge-file-toggle", "", () =>
      this.setExpanded(section, toggle.getAttribute("aria-expanded") !== "true"),
    );
    const chevron = this.el("span", "hilo-judge-file-chevron");
    chevron.innerHTML = ICON_CHEVRON;
    const source = this.el("span", "hilo-judge-file-source");
    toggle.append(chevron, this.el("span", "hilo-judge-file-name", baseName(path)), source);
    const stats = this.el("span", "hilo-judge-file-stats");
    const accept = this.button("hilo-judge-file-accept", "", () => {
      void this.acceptSections([section]);
    });
    accept.innerHTML = ICON_ACCEPT;
    accept.setAttribute("aria-label", JUDGE_STRINGS.acceptFile(path));
    accept.title = JUDGE_STRINGS.acceptFile(path);
    const acceptBatch = this.button("hilo-judge-file-batch", "", () => {
      void this.acceptSections(this.pendingSections(review.reviewId));
    });
    acceptBatch.hidden = true;
    const reject = this.button("hilo-judge-file-reject", "", () => {
      void this.rejectSection(section);
    });
    reject.innerHTML = ICON_REJECT;
    reject.setAttribute("aria-label", JUDGE_STRINGS.rejectFile(path));
    reject.title = JUDGE_STRINGS.rejectFile(path);
    const open = this.button("hilo-judge-file-open", "", () => this.actions.openFile?.(path));
    open.innerHTML = ICON_OPEN;
    open.setAttribute("aria-label", JUDGE_STRINGS.openFile(path));
    open.title = JUDGE_STRINGS.openFile(path);
    open.hidden = !this.actions.openFile;
    header.append(toggle, stats, acceptBatch, reject, accept, open);
    const section: FileSection = {
      key: sectionKey(review.reviewId, path),
      reviewId: review.reviewId,
      path,
      element,
      toggle,
      source,
      stats,
      accept,
      acceptBatch,
      reject,
      open,
      viewport: this.el("div", "hilo-judge-diff-viewport"),
      body: this.el("div", ""),
      state: "pending",
    };
    element.append(header);
    const notes = uncheckedNotes(review, path);
    if (notes.length > 0) {
      const list = this.el("div", "hilo-judge-file-notes");
      list.setAttribute("role", "note");
      list.setAttribute("aria-label", JUDGE_STRINGS.uncheckedNotes);
      for (const message of notes) {
        const note = this.el("p", "hilo-judge-file-note");
        const icon = this.el("span", "hilo-judge-file-note-icon");
        icon.innerHTML = ICON_ALERT;
        note.append(icon, this.el("span", "hilo-judge-file-note-text", message));
        list.append(note);
      }
      element.append(list);
    }
    section.viewport.append(section.body);
    element.append(section.viewport);
    this.drawDiff(section, review);
    this.setExpanded(section, true);
    return section;
  }

  /** (Re)draws the diff of a file: the proposal, or what the user has now in a conflict. */
  private drawDiff(section: FileSection, review = this.reviewsById.get(section.reviewId)): void {
    const file = review?.files.find((entry) => entry.path === section.path);
    const commentable = review !== undefined && !review.terminalPatch;
    const { element, stats } = renderReviewDiff(
      this.doc,
      {
        path: section.path,
        oldText: section.conflict?.currentText ?? file?.base_text ?? "",
        newText: section.conflict?.proposedText ?? file?.proposed_text ?? "",
      },
      commentable
        ? {
            onLineAction: (row, line) => this.openComposer(section, row, line.line, line.text),
            lineActionLabel: JUDGE_STRINGS.commentOnLine,
          }
        : {},
    );
    section.scrollbar?.destroy();
    section.body.replaceWith(element);
    section.body = element;
    section.body.hidden = section.viewport.hidden;
    section.scrollbar = attachThinScrollbar(section.viewport, element, "x", {
      followContent: true,
    });
    section.stats.replaceChildren();
    if (stats.added) section.stats.append(this.el("span", "hilo-judge-added", `+${stats.added}`));
    if (stats.removed) {
      section.stats.append(this.el("span", "hilo-judge-removed", `−${stats.removed}`));
    }
  }

  private setExpanded(section: FileSection, expanded: boolean): void {
    section.toggle.setAttribute("aria-expanded", String(expanded));
    section.body.hidden = !expanded;
    section.viewport.hidden = !expanded;
  }

  /** `✕` on one file: the Host drops it from its change (and closes a change left empty). */
  private async rejectSection(section: FileSection): Promise<void> {
    const review = this.reviewsById.get(section.reviewId);
    if (!review || section.state === "accepted") return;
    await this.run(async () => {
      await this.actions.rejectFile(section.path, review);
      section.state = "rejected";
      section.scrollbar?.destroy();
      section.element.remove();
      this.sections.delete(section.key);
      this.refreshChanges();
      if (!this.fileChanges.has(this.selected)) this.markSelected(this.firstPending()?.path ?? "");
      this.actions.fileChanged?.();
    });
  }

  /** The "+" of a line: a note to the agent about that line, written right under it. */
  private openComposer(section: FileSection, row: HTMLElement, line: number, code: string): void {
    this.composer?.remove();
    const form = this.doc.createElement("form");
    form.className = "hilo-judge-comment";
    const label = this.el("span", "hilo-judge-comment-label", JUDGE_STRINGS.lineLabel(line));
    const input = this.doc.createElement("textarea");
    input.className = "hilo-judge-comment-input";
    input.rows = 1;
    input.maxLength = 8000;
    input.placeholder = JUDGE_STRINGS.commentPlaceholder;
    input.setAttribute("aria-label", JUDGE_STRINGS.commentPlaceholder);
    const send = this.doc.createElement("button");
    send.type = "submit";
    send.className = "hilo-judge-comment-send";
    send.innerHTML = ICON_SEND;
    send.setAttribute("aria-label", JUDGE_STRINGS.sendComment);
    send.title = JUDGE_STRINGS.sendComment;
    const isEmpty = () => input.value.trim() === "";
    // A press outside an empty note closes it; a written one stays until sent or `✕`.
    const onOutside = (event: Event) => {
      if (!form.isConnected) {
        this.doc.removeEventListener("pointerdown", onOutside, true);
        return;
      }
      if (event.target instanceof Node && form.contains(event.target)) return;
      if (isEmpty()) close();
    };
    const close = () => {
      this.doc.removeEventListener("pointerdown", onOutside, true);
      form.remove();
      if (this.composer === form) this.composer = null;
    };
    const dismiss = this.button("hilo-judge-comment-remove", "", close);
    dismiss.innerHTML = ICON_REJECT;
    dismiss.setAttribute("aria-label", JUDGE_STRINGS.discardComment);
    dismiss.title = JUDGE_STRINGS.discardComment;
    const sync = () => {
      send.disabled = this.busy || isEmpty();
      input.style.height = "auto";
      input.style.height = `${input.scrollHeight}px`;
    };
    input.addEventListener("input", sync);
    input.addEventListener("keydown", (event) => {
      if (event.key === "Escape") {
        // Esc only drops an empty note, so a slip of the key never loses what was written.
        if (!isEmpty()) return;
        event.preventDefault();
        close();
      } else if (event.key === "Enter" && !event.shiftKey && !event.isComposing) {
        event.preventDefault();
        form.requestSubmit?.();
      }
    });
    form.addEventListener("submit", (event) => {
      event.preventDefault();
      const text = input.value.trim();
      const review = this.reviewsById.get(section.reviewId);
      if (!text || !review || this.busy) return;
      const added = this.addedNote(line, text);
      let remove: () => void;
      try {
        remove = this.actions.comment(
          { path: section.path, line, code, text },
          review,
          () => added.remove(),
          () => this.revealNote(section, added),
        );
      } catch (error) {
        this.status.textContent = error instanceof Error ? error.message : String(error);
        return;
      }
      this.status.textContent = "";
      added.querySelector("button")?.addEventListener("click", () => {
        remove();
        added.remove();
      });
      this.doc.removeEventListener("pointerdown", onOutside, true);
      form.replaceWith(added);
      if (this.composer === form) this.composer = null;
    });
    const head = this.el("div", "hilo-judge-comment-head");
    head.append(label, dismiss);
    const field = this.el("div", "hilo-judge-comment-field");
    field.append(input, send);
    form.append(head, field);
    row.after(form);
    this.composer = form;
    this.doc.addEventListener("pointerdown", onOutside, true);
    sync();
    input.focus();
  }

  /** Scrolls to a note added to the chat (its card there was clicked) and marks it briefly. */
  private revealNote(section: FileSection, note: HTMLElement): void {
    if (!note.isConnected) return;
    this.setExpanded(section, true);
    this.markSelected(section.path);
    note.scrollIntoView?.({ block: "center" });
    note.classList.remove("is-revealed");
    void note.offsetWidth;
    note.classList.add("is-revealed");
  }

  /** A note sent to the chat, kept under its line until it goes out with a message. */
  private addedNote(line: number, text: string): HTMLElement {
    const card = this.el("div", "hilo-judge-comment");
    card.dataset.state = "added";
    const remove = this.button("hilo-judge-comment-remove", "", () => {});
    remove.innerHTML = ICON_REJECT;
    remove.setAttribute("aria-label", JUDGE_STRINGS.removeComment);
    remove.title = JUDGE_STRINGS.removeComment;
    const head = this.el("div", "hilo-judge-comment-head");
    head.append(
      this.el("span", "hilo-judge-comment-label", JUDGE_STRINGS.addedLabel(line)),
      remove,
    );
    card.append(head, this.el("p", "hilo-judge-comment-text", text));
    return card;
  }

  private pendingSections(reviewId: string): FileSection[] {
    return [...this.sections.values()].filter(
      (section) => section.reviewId === reviewId && section.state === "pending",
    );
  }

  private async acceptSections(sections: readonly FileSection[]): Promise<void> {
    if (sections.length === 0) return;
    await this.run(async () => {
      try {
        for (const section of sections) {
          const review = this.reviewsById.get(section.reviewId);
          if (!review || this.sections.get(section.key) !== section) break;
          this.status.textContent = JUDGE_STRINGS.accepting;
          const outcome = await this.actions.accept(section.path, review);
          this.status.textContent = "";
          if (outcome.type === "conflict") {
            section.state = "conflict";
            section.conflict = outcome;
            section.element.dataset.state = "conflict";
            this.drawDiff(section);
            break;
          }
          if (outcome.type === "moved") {
            this.status.textContent = JUDGE_STRINGS.moved;
            break;
          }
          section.state = "accepted";
          section.element.dataset.state = "accepted";
          section.accept.setAttribute("aria-label", JUDGE_STRINGS.acceptedFile(section.path));
          section.accept.title = JUDGE_STRINGS.acceptedFile(section.path);
          this.setExpanded(section, false);
        }
      } finally {
        this.refreshChanges();
        if (!this.fileChanges.has(this.selected))
          this.markSelected(this.firstPending()?.path ?? "");
        this.actions.fileChanged?.();
      }
    });
  }

  private async run(action: () => Promise<void>): Promise<void> {
    if (this.busy) return;
    this.busy = true;
    this.render();
    try {
      await action();
    } catch (error) {
      this.status.textContent = error instanceof Error ? error.message : String(error);
    } finally {
      this.busy = false;
      this.render();
    }
  }

  private render(): void {
    this.refreshGroups();
    const pendingByReview = new Map<string, { first: FileSection; count: number }>();
    for (const section of this.sections.values()) {
      if (section.state !== "pending") continue;
      const batch = pendingByReview.get(section.reviewId);
      if (batch) batch.count += 1;
      else pendingByReview.set(section.reviewId, { first: section, count: 1 });
    }
    const conflicts = [...this.sections.values()].some((s) => s.state === "conflict");
    this.conflictNotice.hidden = !conflicts;
    this.element.dataset.conflict = String(conflicts);
    for (const section of this.sections.values()) {
      section.accept.disabled = this.busy || section.state !== "pending";
      const batch = pendingByReview.get(section.reviewId);
      const showBatch = batch !== undefined && batch.count > 1 && batch.first === section;
      section.acceptBatch.hidden = !showBatch;
      section.acceptBatch.disabled = this.busy;
      if (showBatch) section.acceptBatch.textContent = JUDGE_STRINGS.acceptBatch(batch.count);
      section.reject.disabled = this.busy || section.state === "accepted";
    }
  }

  private el<K extends keyof HTMLElementTagNameMap>(
    tag: K,
    className: string,
    text?: string,
  ): HTMLElementTagNameMap[K] {
    const element = this.doc.createElement(tag);
    element.className = className;
    if (text !== undefined) element.textContent = text;
    return element;
  }

  private button(className: string, text: string, onClick: () => void): HTMLButtonElement {
    const button = this.doc.createElement("button");
    button.type = "button";
    button.className = className;
    button.textContent = text;
    button.addEventListener("click", onClick);
    return button;
  }
}

function applyStateColors(element: HTMLElement, colors: HiloStateVisualTokens["dark"]): void {
  element.style.setProperty("--judge-state-bg", colors.background);
  element.style.setProperty("--judge-state-border", colors.border);
  element.style.setProperty("--judge-state-text", colors.text);
}
