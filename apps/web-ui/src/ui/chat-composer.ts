import { type PromptInput, createPromptInput } from "@hilo/editor-cm6";
import { readAgentPreferences } from "../stores/preferences/agent-preferences.js";
import { UI_STRINGS } from "./ui-strings.js";

const SVG =
  'xmlns="http://www.w3.org/2000/svg" width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"';
// A heavier stroke than the other icons so the arrow reads at 16px inside the round button.
// One path, not two: the disabled arrow is translucent and overlapping strokes would show lighter.
const SEND_ICON = `<svg ${SVG.replace('stroke-width="2"', 'stroke-width="2.75"')}><path d="M12 19V5M5 12l7-7 7 7"/></svg>`;
const STOP_ICON =
  '<svg xmlns="http://www.w3.org/2000/svg" width="12" height="12" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true"><rect x="5" y="5" width="14" height="14" rx="2"/></svg>';

export interface NativeChatHost {
  send(
    requestId: string,
    messages: readonly { role: "user" | "assistant"; content: string }[],
  ): Promise<string>;
  cancel(requestId: string): Promise<void>;
  /** Fires when local Ollama models or settings change (e.g. a pull completes in Settings). */
  onStatusChanged?(listener: () => void): () => void;
}

/** Something attached to the next message (a note left on a line of a reviewed change). */
export interface ComposerAttachment {
  readonly id: string;
  /** Where it comes from, e.g. `01.cpp:6`. */
  readonly label: string;
  /** What the user wrote, shown on the card. */
  readonly text: string;
  /** Clicking the card shows where the note was left. */
  readonly onOpen?: () => void;
  /** A button on the card, e.g. sending a queued message right away. */
  readonly action?: { readonly label: string; readonly run: () => void };
}

const REMOVE_ICON =
  '<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10" viewBox="0 0 12 12" fill="none" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" aria-hidden="true"><path d="M3 3l6 6M9 3l-6 6"/></svg>';

/** Keeps the CodeMirror draft mounted while the conversation and transport state change. */
export class ChatComposer {
  readonly element: HTMLFormElement;
  private readonly input: PromptInput;
  private readonly attachmentList: HTMLElement;
  private readonly attached = new Map<string, HTMLElement>();
  /** Called when the user removes a card with its ×. */
  onAttachmentRemoved: ((id: string) => void) | null = null;
  private readonly submit: HTMLButtonElement;
  private readonly cancel: HTMLButtonElement;
  private busy = false;
  private pending = false;
  private draftRevision = 0;
  /** Takes a message sent while the agent works; without it such a send does nothing. */
  onBusySend: ((text: string) => void) | null = null;

  constructor(
    doc: Document,
    onSend: (text: string) => void,
    onCancel: () => void,
    mentionPaths?: (query: string) => readonly string[],
    onDraftChange?: (text: string) => void,
  ) {
    const form = doc.createElement("form");
    form.className = "hilo-agent-composer";
    this.element = form;
    this.attachmentList = doc.createElement("div");
    this.attachmentList.className = "hilo-agent-attachments";
    this.attachmentList.hidden = true;
    form.append(this.attachmentList);
    this.input = createPromptInput(form, {
      placeholder: UI_STRINGS.agent.ask,
      ariaLabel: UI_STRINGS.agent.prompt,
      maxLength: 24 * 1024,
      maxHeight: 220,
      ...(mentionPaths ? { mentionPaths } : {}),
      onChange: (text) => {
        this.draftRevision += 1;
        onDraftChange?.(text);
      },
      onSubmit: () => form.requestSubmit(),
      submitWithModEnter: () => readAgentPreferences(doc).submitWithModEnter,
      onMultilineChange: (multiline) => form.classList.toggle("is-multiline", multiline),
    });
    this.submit = doc.createElement("button");
    this.submit.className = "hilo-agent-send";
    this.submit.type = "submit";
    this.submit.innerHTML = SEND_ICON;
    this.submit.setAttribute("aria-label", UI_STRINGS.agent.send);
    this.cancel = doc.createElement("button");
    this.cancel.className = "hilo-agent-stop";
    this.cancel.type = "button";
    this.cancel.innerHTML = STOP_ICON;
    this.cancel.setAttribute("aria-label", UI_STRINGS.agent.cancel);
    this.cancel.addEventListener("click", onCancel);
    form.addEventListener("submit", (event) => {
      event.preventDefault();
      const text = this.input.getText().trim();
      if (this.pending) return;
      if (this.busy) {
        if (text) this.onBusySend?.(text);
      } else if ((text || this.attached.size > 0) && !this.submit.disabled) onSend(text);
    });
    const bar = doc.createElement("div");
    bar.className = "hilo-agent-bar";
    bar.append(this.submit, this.cancel);
    form.append(bar);
  }

  update(state: {
    started: boolean;
    busy: boolean;
    canCancel: boolean;
    pendingLabel: string;
  }): void {
    this.busy = state.busy;
    this.pending = Boolean(state.pendingLabel);
    this.submit.disabled = Boolean(state.pendingLabel) || state.busy;
    this.submit.setAttribute("aria-label", state.pendingLabel || UI_STRINGS.agent.send);
    this.submit.title = state.pendingLabel;
    this.cancel.disabled = !state.canCancel;
    this.submit.hidden = state.busy;
    this.cancel.hidden = !state.busy;
    this.input.setPlaceholder(state.started ? UI_STRINGS.agent.followUp : UI_STRINGS.agent.ask);
  }

  /** Shows a card above the text; it goes with the next message. */
  addAttachment(attachment: ComposerAttachment): void {
    const doc = this.element.ownerDocument;
    this.attached.get(attachment.id)?.remove();
    const card = doc.createElement("div");
    card.className = "hilo-agent-attachment";
    card.dataset.attachmentId = attachment.id;
    card.title = attachment.label;
    const text = doc.createElement("span");
    text.className = "hilo-agent-attachment-text";
    text.textContent = attachment.text;
    const label = doc.createElement("span");
    label.className = "hilo-agent-attachment-label";
    label.textContent = attachment.label;
    const remove = doc.createElement("button");
    remove.type = "button";
    remove.className = "hilo-agent-attachment-remove";
    remove.innerHTML = REMOVE_ICON;
    remove.setAttribute("aria-label", UI_STRINGS.agent.removeAttachment(attachment.label));
    remove.addEventListener("click", () => {
      this.removeAttachment(attachment.id);
      this.onAttachmentRemoved?.(attachment.id);
    });
    card.append(text, label, remove);
    const action = attachment.action;
    if (action) {
      const button = doc.createElement("button");
      button.type = "button";
      button.className = "hilo-agent-attachment-action";
      button.textContent = action.label;
      button.addEventListener("click", action.run);
      card.append(button);
    }
    const open = attachment.onOpen;
    if (open) {
      card.classList.add("is-openable");
      card.tabIndex = 0;
      card.setAttribute("role", "button");
      card.setAttribute("aria-label", UI_STRINGS.agent.openAttachment(attachment.label));
      card.addEventListener("click", (event) => {
        if (!remove.contains(event.target as Node)) open();
      });
      card.addEventListener("keydown", (event) => {
        if (event.target === card && (event.key === "Enter" || event.key === " ")) {
          event.preventDefault();
          open();
        }
      });
    }
    this.attached.set(attachment.id, card);
    this.attachmentList.append(card);
    this.attachmentList.hidden = false;
  }

  removeAttachment(id: string): void {
    this.attached.get(id)?.remove();
    this.attached.delete(id);
    this.attachmentList.hidden = this.attached.size === 0;
  }

  /** Empties the text field (the draft went out with the attachments). */
  clearText(): void {
    this.input.setText("");
  }

  restoreDraft(text: string): void {
    this.input.setText(text);
  }

  get draftText(): string {
    return this.input.getText();
  }

  /** Acknowledge only the draft submitted, even if a later edit has identical text. */
  sentDraft(text: string): () => void {
    const revision = this.draftRevision;
    return () => {
      if (revision === this.draftRevision) this.clearSent(text);
    };
  }

  prependDraft(text: string): void {
    const current = this.input.getText();
    this.input.setText(current ? `${text}\n\n${current}` : text);
  }

  clearSent(text: string): void {
    if (this.input.getText().trim() === text) this.input.setText("");
  }

  destroy(): void {
    this.input.destroy();
  }
}
