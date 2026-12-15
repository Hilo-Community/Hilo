import type { AgentHandle, AgentHost, AgentState } from "./store.js";
import type { AgentStore } from "./store.js";

interface ConnectionCallbacks {
  restoring(): Promise<void> | undefined;
  connecting(): void;
  changed(): void;
  terminalOutput(data: number[]): void;
  sent(text: string): void;
  run(action: () => Promise<void> | undefined): void;
}

/** ACP transport lifecycle and pending delivery, independent of layout and DOM ownership. */
export class AgentSessionConnection {
  handle: AgentHandle | null = null;
  starting = false;
  pendingPrompt: string | null = null;
  private generation = 0;
  private sending = false;
  private delivered: ((accepted: boolean) => void) | undefined;
  private disposed = false;
  /** A clean process exit is resumed on the next interaction. */
  private lost = false;
  private priorSessionId: string | undefined;
  private priorMessages: AgentState["messages"] = [];

  constructor(
    private readonly store: AgentStore,
    private readonly host: AgentHost,
    private readonly identity: { agentId: string; name: string },
    private readonly history: { chatId: string; restore: boolean; cwd?: string } | undefined,
    private readonly callbacks: ConnectionCallbacks,
  ) {}

  /** A dormant session can accept a prompt; readiness only gates delivery to ACP. */
  get canSubmit(): boolean {
    return !this.disposed && this.pendingPrompt === null && !this.store.getState().busy;
  }

  submit(text: string, delivered?: (accepted: boolean) => void): void {
    if (!text || !this.canSubmit) return;
    this.pendingPrompt = text;
    this.delivered = delivered;
    if (this.store.getState().error || this.lost) void this.begin();
    else this.activate();
    this.sendPending();
  }

  /** Bind deferred UI actions and their completion to the session the user saw. */
  runCurrent(
    action: (handle: AgentHandle) => Promise<void> | undefined,
    completed?: () => void,
  ): void {
    const handle = this.handle;
    const generation = this.generation;
    if (this.disposed || this.starting || !handle) return;
    const current = () =>
      !this.disposed && generation === this.generation && this.handle === handle;
    this.callbacks.run(async () => {
      if (!current()) return;
      try {
        await action(handle);
        if (current()) completed?.();
      } catch (error) {
        if (current()) throw error;
      }
    });
  }

  /** Stop only the session the user acted on, including when execution is deferred. */
  cancel(): void {
    this.runCurrent((handle) => handle.cancel());
  }

  activate(): void {
    if (this.disposed || this.store.getState().reconcilableIntents.length > 0) return;
    if ((!this.handle || this.lost) && !this.store.getState().error) void this.begin();
  }
  async begin(): Promise<void> {
    if (this.disposed || this.starting) return;
    const generation = ++this.generation;
    // Never replay an in-flight delivery into a replacement session.
    if (this.sending) this.finishDelivery(false);
    this.callbacks.connecting();
    this.starting = true;
    this.callbacks.changed();
    try {
      await this.callbacks.restoring();
      await this.handle?.stop();
      if (generation !== this.generation) return;
      this.handle = null;
      this.lost = false;
      // A new connection starts a new agent session; the conversation on screen stays.
      this.store.reconnect();
      const { sessionId: resumeSessionId, messages, savedOptions } = this.store.getState();
      this.priorSessionId = resumeSessionId;
      this.priorMessages = this.history ? messages.slice(-8) : [];
      const config = {
        installedAgentId: this.identity.agentId,
        ...(this.history
          ? {
              conversationId: this.history.chatId,
              ...(this.history.cwd ? { expectedWorkspace: this.history.cwd } : {}),
              ...(resumeSessionId ? { resumeSessionId } : {}),
              ...(savedOptions?.length ? { preferredOptions: savedOptions } : {}),
            }
          : {}),
      };
      const handle = await this.host.start(config, (event) => {
        if (generation === this.generation) {
          if (event.type === "stopped") this.lost = true;
          if (event.type === "terminalAuthOutput") this.callbacks.terminalOutput(event.data);
          else this.store.enqueue(event);
        }
      });
      if (generation !== this.generation) await handle.stop();
      else this.handle = handle;
    } catch (error) {
      if (generation === this.generation)
        this.store.setState((s) => ({ ...s, error: String(error) }));
    } finally {
      this.starting = false;
      if (generation === this.generation) {
        this.sendPending();
        this.callbacks.changed();
      }
    }
  }
  sendPending(): void {
    if (this.disposed) return;
    const state = this.store.getState();
    if (state.error && !this.starting && !this.sending) {
      this.finishDelivery(false);
      return;
    }
    const text = this.pendingPrompt;
    const handle = this.handle;
    if (this.starting || this.sending || !text || !handle || !state.ready || state.busy) return;
    this.sending = true;
    this.store.setState((current) => ({ ...current, busy: true, interruptedResponse: false }));
    const generation = this.generation;
    this.callbacks.run(async () => {
      // Delivery is deferred by the panel. Closing/reloading can happen before it runs.
      if (generation !== this.generation) return;
      try {
        const previous = this.priorMessages;
        if (previous.length && state.sessionId !== this.priorSessionId) {
          const context = JSON.stringify(
            previous.map(({ role, text }) => ({ role, text: text.slice(-400) })),
          );
          await handle.prompt(text, context);
        } else {
          await handle.prompt(text);
        }
        if (generation === this.generation && this.handle === handle) {
          this.priorMessages = [];
          this.finishDelivery(true);
          this.callbacks.sent(text);
          this.callbacks.changed();
        }
      } catch (error) {
        // A replaced session must not report its late failure into the current one.
        if (generation === this.generation) {
          this.finishDelivery(false);
          throw error;
        }
      }
    });
  }
  private finishDelivery(accepted: boolean): void {
    const delivered = this.delivered;
    this.delivered = undefined;
    this.pendingPrompt = null;
    this.sending = false;
    delivered?.(accepted);
  }
  dispose(): void {
    if (this.disposed) return;
    this.disposed = true;
    this.generation += 1;
    this.finishDelivery(false);
    const handle = this.handle;
    this.handle = null;
    void handle?.stop().catch(() => undefined);
  }
}
