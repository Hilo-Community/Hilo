import type { CockpitStoreBundle } from "../../stores/index.js";
import { ChatComposer, type NativeChatHost } from "../../ui/chat-composer.js";
import { IncrementalMarkdownCache } from "../../ui/stream-renderer.js";

/** A native local chat request lifecycle; the workspace owns placement and transcript nodes. */
export class NativeChatPane {
  readonly wrapper: HTMLElement;
  readonly composer: ChatComposer;
  readonly status: HTMLElement;
  requestId: string | undefined;

  constructor(
    doc: Document,
    private readonly stores: CockpitStoreBundle,
    private readonly chatId: string,
    private readonly host: NativeChatHost,
    mentionPaths: (query: string) => readonly string[],
    private readonly startTurn: () => void,
    private readonly openSettings?: () => void,
  ) {
    this.wrapper = doc.createElement("div");
    this.wrapper.className = "hilo-agent-panel hilo-native-chat-composer";
    this.status = doc.createElement("div");
    this.status.className = "hilo-agent-status";
    this.status.setAttribute("role", "status");
    this.status.hidden = true;
    this.composer = new ChatComposer(
      doc,
      (text) => void this.send(text),
      () => this.cancel(),
      mentionPaths,
    );
    this.wrapper.append(this.status, this.composer.element);
  }

  clearIdleStatus(): void {
    if (this.requestId) return;
    this.status.replaceChildren();
    this.status.hidden = true;
  }

  private renderStatusError(error: unknown): void {
    const doc = this.wrapper.ownerDocument;
    const message = error instanceof Error ? error.message : String(error);
    const text = doc.createElement("p");
    text.textContent = message;
    this.status.replaceChildren(text);
    const needsOllamaSetup = /ollama|not found|not running|not enough memory|model/i.test(message);
    if (needsOllamaSetup && this.openSettings) {
      const openSettings = doc.createElement("button");
      openSettings.type = "button";
      openSettings.className = "hilo-agent-connect";
      openSettings.dataset.action = "open-agents-settings";
      openSettings.textContent = "Open Agents Settings";
      openSettings.addEventListener("click", () => {
        this.openSettings?.();
      });
      this.status.append(openSettings);
    }
    this.status.hidden = false;
  }

  update(): void {
    this.composer.update({
      started: Boolean(this.stores.sessionsStore.getState().messagesByChatId[this.chatId]?.length),
      busy: Boolean(this.requestId),
      canCancel: Boolean(this.requestId),
      pendingLabel: "",
    });
  }

  private async send(text: string): Promise<void> {
    const host = this.host;
    if (this.requestId) return;
    const requestId = crypto.randomUUID();
    this.requestId = requestId;
    this.status.replaceChildren();
    this.status.hidden = true;
    this.startTurn();
    this.appendMessage("user", text);
    this.composer.clearSent(text);
    this.update();
    const history = (this.stores.sessionsStore.getState().messagesByChatId[this.chatId] ?? [])
      .filter(
        (item): item is typeof item & { role: "user" | "assistant" } => item.role !== "system",
      )
      .slice(-12)
      .map(({ role, content }, index, items) => ({
        role,
        content: index === items.length - 1 ? content : content.slice(-4000),
      }));
    try {
      const reply = await host.send(requestId, history);
      if (this.requestId === requestId && reply) this.appendMessage("assistant", reply);
    } catch (error) {
      if (this.requestId === requestId) {
        this.renderStatusError(error);
      }
    } finally {
      if (this.requestId === requestId) {
        this.requestId = undefined;
        this.update();
      }
    }
  }

  private appendMessage(role: "user" | "assistant", content: string): void {
    const message = {
      chatId: this.chatId,
      messageId: crypto.randomUUID(),
      role,
      content,
      streaming: false,
      renderedHtmlBlocks: new IncrementalMarkdownCache().update(content),
    };
    this.stores.sessionsStore.setState((state) => ({
      ...state,
      messagesByChatId: {
        ...state.messagesByChatId,
        [this.chatId]: [...(state.messagesByChatId[this.chatId] ?? []), message],
      },
    }));
  }

  cancel(): void {
    if (!this.requestId) return;
    const requestId = this.requestId;
    this.requestId = undefined;
    this.update();
    void this.host.cancel(requestId).catch(() => undefined);
  }

  destroy(): void {
    this.cancel();
    this.composer.destroy();
  }
}
