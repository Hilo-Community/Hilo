import { readAgentPreferences } from "../stores/preferences/agent-preferences.js";
import type { ChatComposer } from "../ui/chat-composer.js";
import { UI_STRINGS } from "../ui/ui-strings.js";
import type { AgentSessionConnection } from "./session-connection.js";
import type { AgentStore } from "./store.js";

/** A note attached to the next message from outside the chat (a line of a reviewed change). */
export interface ChatNote {
  readonly id: string;
  readonly label: string;
  /** What the user wrote, shown on the card. */
  readonly text: string;
  /** What the agent receives for it, ahead of the message. */
  readonly prompt: string;
  /** The note went out with a message. */
  readonly onSent?: () => void;
  /** The user removed the card from the message. */
  readonly onRemoved?: () => void;
  /** The user clicked the card: show where the note was left. */
  readonly onOpen?: () => void;
}
const QUEUED_ID = "queued-message";

/** Owns composer attachments and busy-turn delivery; the connection owns ACP transport. */
export class AgentMessageQueue {
  private queued: string | null = null;
  private readonly notes = new Map<string, ChatNote>();
  private disposed = false;
  private queuedSending = false;
  private readonly failedDrafts = new Map<string, string>();
  private nextFailedId = 0;

  constructor(
    private readonly composer: ChatComposer,
    private readonly store: AgentStore,
    private readonly connection: AgentSessionConnection,
    private readonly goToEnd: () => void,
    private readonly activate: () => void,
    private readonly submit: (text: string, delivered?: (accepted: boolean) => void) => void,
    private readonly interrupt: () => void,
  ) {
    composer.onBusySend = (text) => this.queueMessage(text);
    composer.onAttachmentRemoved = (id) => {
      if (id === QUEUED_ID) this.queued = null;
      this.failedDrafts.delete(id);
      const note = this.notes.get(id);
      this.notes.delete(id);
      note?.onRemoved?.();
    };
  }

  onTurnStateChanged(): void {
    // Leave the store notification before sending (which changes the store again).
    if (this.queued !== null && !this.store.getState().busy)
      queueMicrotask(() => this.flushQueued());
  }

  dispose(): void {
    this.disposed = true;
    this.queued = null;
    this.notes.clear();
    this.failedDrafts.clear();
  }

  attachNote(note: ChatNote): (() => void) | null {
    if (this.disposed) return null;
    this.notes.set(note.id, note);
    this.composer.addAttachment({
      id: note.id,
      label: note.label,
      text: note.text,
      ...(note.onOpen ? { onOpen: note.onOpen } : {}),
    });
    this.activate();
    return () => {
      if (this.notes.get(note.id) !== note) return;
      this.notes.delete(note.id);
      this.composer.removeAttachment(note.id);
    };
  }

  private queueMessage(text: string): void {
    this.goToEnd();
    this.queued = this.queued === null ? text : `${this.queued}\n\n${text}`;
    this.composer.clearText();
    const interrupt = () => this.interrupt();
    this.composer.addAttachment({
      id: QUEUED_ID,
      label: "Queued",
      text: this.queued,
      // Sent by hand from the queue: the running turn stops, then the message goes.
      action: { label: "Send now", run: interrupt },
    });
    if (readAgentPreferences(this.composer.element.ownerDocument).newMessages === "Interrupt")
      interrupt();
  }
  /** Puts a waiting message back in the field. */
  restoreQueuedDraft(): void {
    if (this.queued === null || this.queuedSending) return;
    const text = this.queued;
    this.queued = null;
    this.composer.removeAttachment(QUEUED_ID);
    this.composer.prependDraft(text);
  }
  private flushQueued(): void {
    const state = this.store.getState();
    if (this.disposed || this.queuedSending || this.queued === null || !this.connection.canSubmit)
      return;
    if (state.error) {
      this.restoreQueuedDraft();
      return;
    }
    const text = this.queued;
    this.queuedSending = true;
    this.submit(text, (accepted) => {
      this.queuedSending = false;
      if (this.disposed || !accepted || this.queued !== text) return;
      this.queued = null;
      this.composer.removeAttachment(QUEUED_ID);
    });
  }
  private retainFailedDraft(text: string): void {
    if (
      !text ||
      this.composer.draftText.trim() === text ||
      [...this.failedDrafts.values()].includes(text)
    )
      return;
    const id = `unsent-message-${++this.nextFailedId}`;
    this.failedDrafts.set(id, text);
    this.composer.addAttachment({
      id,
      label: UI_STRINGS.agent.unsentMessage,
      text,
      action: {
        label: UI_STRINGS.agent.restoreDraft,
        run: () => {
          this.composer.prependDraft(text);
          this.composer.removeAttachment(id);
          this.failedDrafts.delete(id);
        },
      },
    });
  }
  /** The user's message, with the attached notes ahead of it. */
  submitWithNotes(text: string): void {
    if (this.disposed || !this.connection.canSubmit) return;
    const notes = [...this.notes.values()];
    const clearDraft = this.composer.sentDraft(text);
    this.submit(
      [...notes.map((note) => note.prompt), text].filter(Boolean).join("\n\n"),
      (accepted) => {
        if (this.disposed) return;
        if (!accepted) {
          this.retainFailedDraft(text);
          return;
        }
        clearDraft();
        for (const note of notes) {
          // A newly attached note can reuse an ID while this send is pending.
          if (this.notes.get(note.id) === note) {
            this.notes.delete(note.id);
            this.composer.removeAttachment(note.id);
          }
          note.onSent?.();
        }
      },
    );
  }
}
