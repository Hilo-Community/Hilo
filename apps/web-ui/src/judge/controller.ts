import type { HiloEditorView } from "@hilo/editor-cm6";
import { HILO_STATE_META } from "@hilo/protocol-types";
import type { ChatNote } from "../agent/panel.js";
import type { FileChange } from "../agent/views/changes-view.js";
import { type AcceptOutcome, JudgeReviewPanel, type LineNote } from "./review-panel.js";
import { JUDGE_STRINGS } from "./strings.js";
import type { JudgeEvent, JudgeHost, JudgeReview } from "./types.js";

export interface JudgeControllerOptions {
  readonly host: JudgeHost;
  readonly editorView: HiloEditorView;
  /** Where progress and "ready for review" notices go (above the editor, in Zone 4). */
  readonly banner: HTMLElement;
  /** Shows the review (its own diff view) in place of the editor, which stays mounted. */
  readonly showReview: (element: HTMLElement, panel: JudgeReviewPanel, activate: boolean) => void;
  readonly updateReviewTree?: () => void;
  /** Redraws the file tree's review marks without changing what is shown. */
  readonly refreshReviewMarks?: () => void;
  readonly closeReview: () => void;
  readonly dismissReview?: () => void;
  /**
   * Attaches a note to the next message of its originating chat, or the active agent chat
   * for proposals without a chat.
   */
  readonly attachToAgentChat?: (note: ChatNote, chatId?: string) => (() => void) | null;
  /** The name of a chat, for the heading of its changes in the Changes tab. */
  readonly chatTitle?: (chatId: string) => string | undefined;
  /** Leaves the review for the editor, showing that file there. */
  readonly revealFile?: (path: string) => void;
  /** Shows a project file in the editor. */
  readonly openFile: (path: string) => Promise<void>;
  /** Reloads files from disk when a terminal agent edit was rolled back or updated externally. */
  readonly reloadDiskFiles?: (paths: readonly string[]) => Promise<void>;
  readonly activeFile?: () => string;
  readonly workspaceRoot?: () => string;
}

/**
 * The Judge in the cockpit (`LOT-015`): progress of verifications, the reviews the Host has
 * ready, accepting them through the editor, and the states the Host gives each range.
 */
export class JudgeController {
  private readonly reviews = new Map<string, JudgeReview>();
  private panel: JudgeReviewPanel | null = null;
  private noteCount = 0;
  private unlisten: (() => void) | null = null;

  constructor(
    private readonly doc: Document,
    private readonly options: JudgeControllerOptions,
  ) {
    options.banner.hidden = true;
  }

  async start(): Promise<void> {
    this.unlisten = await this.options.host.listen((event) => this.handle(event));
    for (const review of await this.options.host.reviews()) {
      this.reviews.set(review.reviewId, review);
      if (this.inWorkspace(review)) this.openReview(review.reviewId, false);
    }
  }

  /** The pending changes shown, if any. */
  getPanel(): JudgeReviewPanel | null {
    return this.panel;
  }

  /**
   * Shows a change in the Changes tab, alongside the others still pending (a newer version of a
   * change shown replaces it in place).
   */
  openReview(reviewId: string, activate = true): void {
    const review = this.reviews.get(reviewId);
    if (!review || !this.inWorkspace(review)) return;
    if (this.panel) this.panel.addReview(review);
    else {
      this.panel = new JudgeReviewPanel(
        this.doc,
        review,
        {
          accept: (path, entry) => this.accept(entry, path),
          reject: (entry) => this.options.host.reject(entry.reviewId),
          rejectFile: (path, entry) => this.options.host.rejectFile(entry.reviewId, path),
          comment: (note, entry, detached, reveal) =>
            this.comment(note, entry.chatId ?? undefined, detached, reveal),
          close: () => {
            if (this.options.dismissReview) this.options.dismissReview();
            else this.closePanel();
          },
          fileChanged: () => this.options.updateReviewTree?.(),
          ...(this.options.revealFile ? { openFile: this.options.revealFile } : {}),
          ...(this.options.chatTitle ? { chatTitle: this.options.chatTitle } : {}),
        },
        this.options.activeFile?.(),
      );
    }
    this.options.showReview(this.panel.element, this.panel, activate);
    this.setBanner(null);
  }

  /** Opens the pending proposal represented by a chat's turn summary. */
  openChatReview(chatId: string, changes: readonly FileChange[]): boolean {
    const panel = this.panel;
    const match = this.findChatReview(chatId, changes);
    if (!panel || !match) return false;
    this.options.showReview(panel.element, panel, true);
    return panel.selectFile(match.path, match.reviewId);
  }

  hasChatReview(chatId: string, changes: readonly FileChange[]): boolean {
    return this.findChatReview(chatId, changes) !== undefined;
  }

  private findChatReview(
    chatId: string,
    changes: readonly FileChange[],
  ): { path: string; reviewId: string } | undefined {
    const panel = this.panel;
    if (!panel) return;
    for (const change of changes) {
      const preview = change.preview;
      if (!preview) continue;
      for (const review of panel.reviews) {
        if (review.chatId !== chatId || !this.inWorkspace(review)) continue;
        const matchingFile = review.files.some(
          (file) => file.path === change.path && file.proposed_text === preview.newText,
        );
        if (matchingFile && panel.hasPendingFile(change.path, review.reviewId)) {
          return { path: change.path, reviewId: review.reviewId };
        }
      }
    }
  }

  workspaceChanged(): void {
    this.closePanel();
    this.setBanner(null);
    for (const review of this.reviews.values()) {
      if (this.inWorkspace(review)) this.openReview(review.reviewId, false);
    }
  }

  private inWorkspace(review: JudgeReview): boolean {
    const current = this.options.workspaceRoot?.();
    return (
      current === undefined ||
      review.workspaceRoot === undefined ||
      review.workspaceRoot === current
    );
  }

  /** Draws the Host's states for the document now in the editor (after a switch). */
  async refreshStates(): Promise<void> {
    const snapshot = this.options.editorView.getStoreSnapshot();
    const decorations = await this.options.host.documentStates(
      snapshot.documentId,
      snapshot.sessionGeneration,
    );
    const now = this.options.editorView.getStoreSnapshot();
    if (
      decorations.length > 0 &&
      now.documentId === snapshot.documentId &&
      now.sessionGeneration === snapshot.sessionGeneration &&
      now.revision === snapshot.revision
    ) {
      this.options.editorView.setValidationDecorations(decorations);
    }
  }

  dispose(): void {
    this.unlisten?.();
    this.unlisten = null;
    this.closePanel();
  }

  private handle(event: JudgeEvent): void {
    switch (event.type) {
      case "verifying":
        this.setBanner(JUDGE_STRINGS.verifying(event.attempt));
        break;
      case "firstVerdict": {
        const seconds = (event.elapsedMs / 1000).toFixed(1);
        this.setBanner(
          event.state === "FailedRed"
            ? JUDGE_STRINGS.firstVerdict(HILO_STATE_META[event.state].labelEn, seconds)
            : JUDGE_STRINGS.firstCheckPassed(seconds),
        );
        break;
      }
      case "retrying":
        this.setBanner(JUDGE_STRINGS.retrying(event.attempt));
        break;
      case "error":
        this.setBanner(event.reason);
        break;
      case "reviewReady": {
        const openPatch =
          event.review.terminalPatch === true && !this.reviews.has(event.review.reviewId);
        this.reviews.set(event.review.reviewId, event.review);
        if (!this.inWorkspace(event.review)) break;
        this.openReview(event.review.reviewId, openPatch);
        break;
      }
      case "reviewClosed":
        this.reviews.delete(event.reviewId);
        this.panel?.removeReview(event.reviewId);
        if (this.panel?.isEmpty) this.closePanel();
        else this.options.refreshReviewMarks?.();
        break;
      case "diskFilesChanged":
        void this.options.reloadDiskFiles?.(event.paths);
        break;
      case "states": {
        const snapshot = this.options.editorView.getStoreSnapshot();
        if (
          snapshot.documentId === event.documentId &&
          snapshot.sessionGeneration === event.sessionGeneration
        ) {
          this.options.editorView.setValidationDecorations(event.decorations);
        }
        break;
      }
    }
  }

  /**
   * A note on a line goes with the user's next message in the originating chat. Sending it decides
   * nothing: a note can be a question, so the change stays pending until its ✕ or ○.
   */
  private comment(
    note: LineNote,
    chatId: string | undefined,
    detached: () => void,
    reveal: () => void,
  ): () => void {
    this.noteCount += 1;
    const name = note.path.split("/").pop() || note.path;
    const remove = this.options.attachToAgentChat?.(
      {
        id: `judge-note-${this.noteCount}`,
        label: `${name}:${note.line}`,
        text: note.text,
        prompt: JUDGE_STRINGS.lineNote(note.path, note.line, note.code, note.text),
        onSent: detached,
        onRemoved: detached,
        // Back to the Changes tab, on the note.
        onOpen: () => {
          const panel = this.panel;
          if (!panel) return;
          this.options.showReview(panel.element, panel, true);
          reveal();
        },
      },
      chatId,
    );
    if (!remove) {
      throw new Error(chatId ? JUDGE_STRINGS.noOriginChat : JUDGE_STRINGS.noAgentChat);
    }
    return remove;
  }

  private async accept(review: JudgeReview, path: string): Promise<AcceptOutcome> {
    if (!this.inWorkspace(review)) return { type: "moved" };
    await this.options.openFile(path);
    // The Host plans on its revision; an edit still on its way to it means planning again.
    for (let attempt = 0; attempt < 3; attempt += 1) {
      await this.options.editorView.waitForDocumentSync();
      const snapshot = this.options.editorView.getStoreSnapshot();
      if (snapshot.documentId !== path || !this.inWorkspace(review)) return { type: "moved" };
      const response = await this.options.host.accept(
        review.reviewId,
        path,
        snapshot.documentId,
        snapshot.sessionGeneration,
      );
      if (!this.inWorkspace(review)) return { type: "moved" };
      if (response.type === "conflict") return response;
      if (
        this.options.editorView.applyAcceptedChange(
          snapshot.documentId,
          snapshot.sessionGeneration,
          response.baseRevision,
          response.changes,
          response.taskId,
        )
      ) {
        await this.options.editorView.waitForDocumentSync();
        return response;
      }
      await new Promise((resolve) => setTimeout(resolve, 20));
    }
    return { type: "moved" };
  }

  private closePanel(): void {
    if (!this.panel) return;
    this.panel.destroy();
    this.panel = null;
    this.options.closeReview();
  }

  private setBanner(text: string | null): void {
    const banner = this.options.banner;
    banner.replaceChildren();
    banner.hidden = text === null;
    if (text === null) return;
    const message = this.doc.createElement("span");
    message.className = "hilo-judge-banner-text";
    message.textContent = text;
    banner.append(message);
    const dismiss = this.doc.createElement("button");
    dismiss.type = "button";
    dismiss.className = "hilo-judge-banner-dismiss";
    dismiss.textContent = "×";
    dismiss.setAttribute("aria-label", JUDGE_STRINGS.dismiss);
    dismiss.addEventListener("click", () => this.setBanner(null));
    banner.append(dismiss);
  }
}
