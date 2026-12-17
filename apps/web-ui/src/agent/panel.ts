import { SPINNER_ICON } from "../settings/agents/agent-marks.js";
import { ChatComposer } from "../ui/chat-composer.js";
import { ChatScroll } from "../ui/chat-scroll.js";
import { UI_STRINGS } from "../ui/ui-strings.js";
import { AgentMessageQueue, type ChatNote } from "./message-queue.js";
import { AgentSessionConnection } from "./session-connection.js";
import { type AgentHost, type AgentState, AgentStore } from "./store.js";
import { classifyAcpError, deriveConnectionStatus } from "./tools/diagnostics.js";
import { isWorktreePath } from "./tools/tool-details.js";
import { TranscriptKeeper } from "./transcript/transcript-keeper.js";
import { authChoiceCard, authenticationCards } from "./views/auth-panel.js";
import type { FileChange } from "./views/changes-view.js";
import { ConversationView } from "./views/conversation-view.js";
import { formatDuration } from "./views/duration.js";
import { OptionBar } from "./views/option-bar.js";
import { ConnectionDiagnosticView, RecoveryView } from "./views/recovery-view.js";
import { TerminalLoginView } from "./views/terminal-login-view.js";

export type { ChatNote } from "./message-queue.js";

export interface AgentPanelOptions {
  host: AgentHost;
  openLocation: (path: string, line: number) => Promise<void>;
  identity: { agentId: string; name: string };
  autoStart?: boolean;
  store?: AgentStore;
  /** The panel comes from a previous run when restore is true. */
  history?: { chatId: string; restore: boolean; cwd?: string };
  mentionPaths?: (query: string) => readonly string[];
  openReview?: (changes: readonly FileChange[]) => boolean;
  hasPendingReview?: (changes: readonly FileChange[]) => boolean;
  /** Optional quick-navigation callback to open Agent / External Agents Settings directly. */
  openSettings?: (section?: "agents" | "external-agents") => void;
}

type LegacyPanelArguments = [
  openLocation?: AgentPanelOptions["openLocation"],
  identity?: AgentPanelOptions["identity"],
  autoStart?: boolean,
  store?: AgentStore,
  history?: AgentPanelOptions["history"],
  mentionPaths?: AgentPanelOptions["mentionPaths"],
  openReview?: AgentPanelOptions["openReview"],
  hasPendingReview?: AgentPanelOptions["hasPendingReview"],
];

// Keep the exported positional API working for existing package consumers.
function panelOptions(
  options: AgentPanelOptions | AgentHost,
  legacy: LegacyPanelArguments,
): AgentPanelOptions {
  if ("host" in options) return options;
  const [
    openLocation,
    identity,
    autoStart,
    store,
    history,
    mentionPaths,
    openReview,
    hasPendingReview,
  ] = legacy;
  if (!openLocation || !identity)
    throw new TypeError("AgentPanel requires openLocation and identity");
  return {
    host: options,
    openLocation,
    identity,
    ...(autoStart !== undefined ? { autoStart } : {}),
    ...(store ? { store } : {}),
    ...(history ? { history } : {}),
    ...(mentionPaths ? { mentionPaths } : {}),
    ...(openReview ? { openReview } : {}),
    ...(hasPendingReview ? { hasPendingReview } : {}),
  };
}

const SVG =
  'xmlns="http://www.w3.org/2000/svg" width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"';
const SANDBOX_ICON = `<svg ${SVG}><rect x="4" y="11" width="16" height="10" rx="2"/><path d="M8 11V8a4 4 0 0 1 8 0v3"/></svg>`;
/** Generic ACP panel. Its DOM and subscriptions never own or replace the CodeMirror view. */
export class AgentPanel {
  readonly element: HTMLElement;
  readonly store: AgentStore;
  private readonly connection: AgentSessionConnection;
  private disposed = false;
  private restoring: Promise<void> | undefined;
  /** Sign-in requests already opened, so each page opens once per session. */
  private readonly signInOpened = new Set<string>();
  private readonly unsubscribe: () => void;
  private readonly keeper: TranscriptKeeper | null;
  private readonly composer: ChatComposer;
  private readonly messageQueue: AgentMessageQueue;
  private stopDensityWatch: (() => void) | undefined;
  private readonly start: HTMLButtonElement;
  private readonly recoveryView: RecoveryView;
  private readonly connectionDiagnostic: ConnectionDiagnosticView;
  private readonly connectionBadge: HTMLElement;
  private readonly scroll: ChatScroll;
  private readonly conversation = new ConversationView();
  private readonly error: HTMLElement;
  private readonly status: HTMLElement;
  private transcriptSaveFailed = false;
  private readonly transcriptNotice: HTMLElement;
  private readonly busyMark: HTMLElement;
  private readonly busyTime: HTMLElement;
  private readonly options: OptionBar;
  private tick: ReturnType<typeof setInterval> | undefined;
  private readonly login: TerminalLoginView;
  private readonly signInBar: HTMLElement;
  private readonly host: AgentHost;
  private readonly openLocation: AgentPanelOptions["openLocation"];
  private readonly identity: AgentPanelOptions["identity"];
  private readonly history: AgentPanelOptions["history"];
  private readonly openReview: AgentPanelOptions["openReview"];
  private readonly hasPendingReview: AgentPanelOptions["hasPendingReview"];
  private readonly openSettingsOption: AgentPanelOptions["openSettings"];
  constructor(doc: Document, options: AgentPanelOptions);
  /** @deprecated Pass named AgentPanelOptions instead. */
  constructor(
    doc: Document,
    host: AgentHost,
    openLocation: AgentPanelOptions["openLocation"],
    identity: AgentPanelOptions["identity"],
    autoStart?: boolean,
    store?: AgentStore,
    history?: AgentPanelOptions["history"],
    mentionPaths?: AgentPanelOptions["mentionPaths"],
    openReview?: AgentPanelOptions["openReview"],
    hasPendingReview?: AgentPanelOptions["hasPendingReview"],
  );
  constructor(
    doc: Document,
    options: AgentPanelOptions | AgentHost,
    ...legacy: LegacyPanelArguments
  ) {
    const {
      host,
      openLocation,
      identity,
      autoStart = true,
      store = new AgentStore(),
      history,
      mentionPaths,
      openReview,
      hasPendingReview,
      openSettings,
    } = panelOptions(options, legacy);
    this.host = host;
    this.openLocation = openLocation;
    this.identity = identity;
    this.history = history;
    this.openReview = openReview;
    this.hasPendingReview = hasPendingReview;
    this.openSettingsOption = openSettings;
    this.store = store;
    this.keeper =
      history && host.transcripts
        ? new TranscriptKeeper(
            store,
            host.transcripts,
            history.chatId,
            identity.agentId,
            (failed) => {
              this.transcriptSaveFailed = failed;
              if (!this.disposed) this.renderControls(this.store.getState());
            },
          )
        : null;
    this.connection = new AgentSessionConnection(store, host, identity, history, {
      restoring: () => this.restoring,
      connecting: () => this.signInOpened.clear(),
      changed: () => {
        this.render();
        this.messageQueue.onTurnStateChanged();
      },
      terminalOutput: (data) => this.login.write(data),
      sent: () => {},
      run: (action) => this.run(action),
    });
    this.login = new TerminalLoginView(
      doc,
      () => this.connection.handle,
      (action) => this.run(action),
    );
    this.element = doc.createElement("section");
    this.element.className = "hilo-agent-panel";
    this.element.setAttribute("aria-label", identity.name);
    this.start = this.button(UI_STRINGS.agent.retry, () => void this.connection.begin());
    this.start.className = "hilo-agent-connect";
    this.scroll = new ChatScroll(doc);
    const output = this.scroll.viewport;
    this.recoveryView = new RecoveryView(doc);
    this.connectionDiagnostic = new ConnectionDiagnosticView(doc);
    // A file the agent mentions (`[App.jsx](<src/App.jsx:6>)`) opens in the editor at that line.
    const openReference = (event: Event) => {
      // A web address the user clicked opens in their browser, never inside the app.
      const link = (event.target as Element | null)?.closest<HTMLElement>(".hilo-agent-link");
      const url = link?.dataset.url;
      if (url && /^https?:\/\/[^\s]+$/i.test(url) && this.host.openLink) {
        event.preventDefault();
        const open = this.host.openLink;
        this.run(() => open(url));
        return;
      }
      const ref = (event.target as Element | null)?.closest<HTMLElement>(".hilo-agent-ref");
      const path = ref?.dataset.path;
      const line = Number(ref?.dataset.line);
      if (path && isWorktreePath(path) && Number.isSafeInteger(line) && line > 0) {
        event.preventDefault();
        this.run(() => this.openLocation(path, line));
      }
    };
    output.addEventListener("click", openReference);
    // Text that acts as a link opens with Enter, as a link does.
    output.addEventListener("keydown", (event) => {
      if (event.key === "Enter") openReference(event);
    });
    this.error = doc.createElement("p");
    this.error.setAttribute("role", "status");
    this.status = doc.createElement("div");
    this.status.className = "hilo-agent-status";
    this.status.append(this.error, this.start);
    this.transcriptNotice = doc.createElement("p");
    this.transcriptNotice.className = "hilo-agent-save-notice";
    this.transcriptNotice.setAttribute("role", "status");
    this.transcriptNotice.append(
      UI_STRINGS.agent.transcriptSaveFailed,
      this.button(UI_STRINGS.agent.retrySave, () => void this.flushTranscript()),
    );
    this.composer = new ChatComposer(
      doc,
      (text) => this.messageQueue.submitWithNotes(text),
      () => {
        // Stopping gives a waiting message back instead of sending it.
        this.messageQueue.restoreQueuedDraft();
        this.connection.cancel();
      },
      mentionPaths,
      (text) => this.keeper?.changeDraft(text),
    );
    // The sandbox the agent runs in, and a spinner while it connects or works.
    const meta = doc.createElement("div");
    meta.className = "hilo-agent-meta";
    const sandbox = doc.createElement("span");
    sandbox.className = "hilo-agent-sandbox";
    sandbox.title = UI_STRINGS.agent.sandboxHint;
    sandbox.insertAdjacentHTML("afterbegin", SANDBOX_ICON);
    sandbox.append(UI_STRINGS.agent.sandbox);
    this.busyMark = doc.createElement("span");
    this.busyMark.className = "hilo-agent-busy";
    this.busyMark.setAttribute("aria-hidden", "true");
    this.busyMark.innerHTML = SPINNER_ICON;
    this.busyTime = doc.createElement("span");
    this.busyTime.className = "hilo-agent-busy-time";
    this.options = new OptionBar(doc, this.element, (optionId, value) =>
      this.connection.runCurrent((handle) => handle.setOption?.(optionId, value)),
    );
    this.connectionBadge = doc.createElement("span");
    this.connectionBadge.className = "hilo-agent-connection-status";
    this.connectionBadge.setAttribute("role", "status");
    this.connectionBadge.setAttribute("aria-live", "polite");
    this.connectionBadge.hidden = true;
    const end = doc.createElement("span");
    end.className = "hilo-agent-meta-end";
    end.append(this.connectionBadge, this.options.element, this.busyTime, this.busyMark);
    meta.append(sandbox, end);
    this.signInBar = doc.createElement("div");
    this.signInBar.className = "hilo-agent-auth-bar";
    this.signInBar.hidden = true;
    this.element.append(
      this.recoveryView.element,
      this.scroll.element,
      this.signInBar,
      this.connectionDiagnostic.element,
      this.status,
      this.transcriptNotice,
      this.composer.element,
      meta,
    );
    // Getting ready to type is the user's signal: connect in the background meanwhile, so a
    // restored chat answers its first message as fast as a live one.
    this.composer.element.addEventListener("focusin", () => this.activate());
    this.messageQueue = new AgentMessageQueue(
      this.composer,
      this.store,
      this.connection,
      () => this.scroll.goToEnd(),
      () => this.activate(),
      (text, delivered) => this.submit(text, delivered),
      () => this.connection.cancel(),
    );
    this.unsubscribe = store.subscribe(() => {
      this.keeper?.changed();
      this.connection.sendPending();
      this.render();
      this.messageQueue.onTurnStateChanged();
    });
    this.render();
    const transcriptRestore = history?.restore
      ? this.keeper?.restore((text) => {
          if (!this.disposed) this.composer.restoreDraft(text);
        })
      : undefined;
    const recoveryLoad = host.recovery
      ? host.recovery
          .snapshot({
            ...(history?.cwd ? { expectedWorkspace: history.cwd } : {}),
            ...(history?.chatId ? { conversationId: history.chatId } : {}),
          })
          .then((snapshot) => {
            if (!this.disposed) this.store.setRecoverySnapshot(snapshot);
          })
          .catch(() => undefined)
      : undefined;
    if (transcriptRestore || recoveryLoad) {
      this.restoring = Promise.all([transcriptRestore, recoveryLoad]).then(() => undefined);
    }
    // A change of tool call density (Settings) redraws what is already on screen.
    const view = doc.defaultView;
    if (view?.MutationObserver) {
      const observer = new view.MutationObserver(() => this.render());
      observer.observe(doc.documentElement, { attributeFilter: ["data-tool-density"] });
      this.stopDensityWatch = () => observer.disconnect();
    }
    if (autoStart) void this.beginAfterRecovery();
  }
  private async beginAfterRecovery(): Promise<void> {
    await this.restoring;
    if (this.disposed || this.store.getState().reconcilableIntents.length > 0) return;
    await this.connection.begin();
  }
  /**
   * Attaches a note to the next message, as a card above the text. Returns how to take it back
   * (null once the chat is closed).
   */
  attachNote(note: ChatNote): (() => void) | null {
    return this.messageQueue.attachNote(note);
  }

  /** Sends `text` as the next prompt, connecting (or reconnecting) first when needed. */
  private submit(text: string, delivered?: (accepted: boolean) => void): void {
    if (!this.connection.canSubmit) return;
    this.scroll.startTurn();
    this.connection.submit(text, delivered);
    this.renderControls(this.store.getState());
  }
  /** Sends the user's last request again, as a new turn: the answer below it stays readable. */
  private retry(): void {
    const last = [...this.store.getState().messages]
      .reverse()
      .find((message) => message.role === "user" && message.text.trim());
    if (last) this.submit(last.text);
  }
  /**
   * Restored or ended sessions stay dormant until the user interacts (focus or a message); the
   * chat itself always looks like a normal, connected one.
   */
  activate(): void {
    this.connection.activate();
  }
  /** Whether the Host can sign this agent out (the panel's menu offers it only then). */
  canSignOut(): boolean {
    return this.host.signOut !== undefined;
  }
  /** Stops the session and starts the agent again. */
  reload(): void {
    void this.connection.begin();
  }
  /** Signs the agent out; the next message reconnects, which asks how to sign in. */
  logOut(): void {
    this.run(async () => {
      await this.host.signOut?.(this.identity.agentId);
    });
  }
  /** Signs the agent out and connects again, which asks how to sign in. */
  reauthenticate(): void {
    this.run(async () => {
      await this.host.signOut?.(this.identity.agentId);
      await this.connection.begin();
    });
  }
  private button(label: string, click: () => void, className = ""): HTMLButtonElement {
    const button = this.element.ownerDocument.createElement("button");
    button.type = "button";
    if (className) button.className = className;
    button.textContent = label;
    button.addEventListener("click", click);
    return button;
  }
  private run(action: () => Promise<void> | undefined): void {
    void Promise.resolve()
      .then(() => {
        if (!this.disposed) return action();
      })
      .catch((error: unknown) => {
        if (!this.disposed)
          this.store.setState((s) => ({ ...s, busy: false, error: String(error) }));
      });
  }
  refreshReviewActions(): void {
    if (this.hasPendingReview) this.conversation.refreshReviewActions(this.hasPendingReview);
  }

  private resolveSettingsAction(): (() => void) | undefined {
    const targetSection = this.identity.agentId === "hilo-local-acp" ? "agents" : "external-agents";
    if (this.openSettingsOption) {
      return () => this.openSettingsOption?.(targetSection);
    }
    const doc = this.element.ownerDocument;
    const settingsButton = doc.querySelector<HTMLButtonElement>(".hilo-settings-btn");
    const settingsPage = doc.querySelector<HTMLElement>(".hilo-settings-page");
    if (!settingsButton && !settingsPage) return undefined;
    return () => {
      settingsButton?.click();
      const targetLabel = targetSection === "agents" ? "Agents" : "External Agents";
      const navButton = [
        ...(doc.querySelectorAll<HTMLButtonElement>(".hilo-settings-categories button") ?? []),
      ].find((btn) => btn.textContent === targetLabel);
      navButton?.click();
      if (targetSection === "external-agents") {
        const registrySearch = doc.querySelector<HTMLInputElement>(".hilo-registry-search input");
        if (registrySearch) {
          registrySearch.value = this.identity.name;
          registrySearch.dispatchEvent(new Event("input", { bubbles: true }));
        }
      }
    };
  }

  private render(): void {
    const s = this.store.getState();
    this.renderSignIn(s);
    this.renderControls(s);
    this.recoveryView.render(
      s.restoredProposals,
      s.reconcilableIntents,
      (label, click, className) => this.button(label, click, className),
      {
        openLocation: (path, line) => this.run(() => this.openLocation(path, line)),
        verifyProposal: (setId) =>
          this.run(async () => {
            const recovery = this.host.recovery;
            if (!recovery) return;
            const outcome = await recovery.verifyProposal(setId, this.history?.cwd);
            if (outcome.type === "staleBaseMismatch") {
              this.store.markProposalStaleMismatch(outcome.setId, outcome.mismatch);
            } else {
              this.store.removeRestoredProposal(setId);
            }
          }),
        dismissProposal: (setId) =>
          this.run(async () => {
            await this.host.recovery?.dismissProposal(setId, this.history?.cwd);
            this.store.removeRestoredProposal(setId);
          }),
        reconcileIntent: (taskId, idempotencyKey, resolution) =>
          this.run(async () => {
            await this.host.recovery?.reconcileIntent({
              taskId,
              idempotencyKey,
              resolution,
              ...(this.history?.cwd ? { expectedWorkspace: this.history.cwd } : {}),
            });
            this.store.removeReconcilableIntent(taskId, idempotencyKey);
          }),
      },
    );
    const prompt = this.conversation.render(
      this.scroll.content,
      s,
      (label, click) => this.button(label, click),
      {
        openLocation: (path, line) => this.run(() => this.openLocation(path, line)),
        answer: (id, allow) =>
          this.connection.runCurrent(
            (handle) => handle.answer(id, allow),
            () => this.store.answered(id),
          ),
        retry: () => this.retry(),
        ...(this.openReview ? { openReview: this.openReview } : {}),
        ...(this.hasPendingReview ? { hasPendingReview: this.hasPendingReview } : {}),
      },
    );
    // History can be restored while a prompt is still waiting for the agent to connect.
    this.scroll.rendered(prompt, this.connection.pendingPrompt === null);
    this.login.fit();
    this.openSignInPages();
  }
  /** The status line, connection status indicator, diagnostic recovery card, composer and busy mark. */
  private renderControls(s: AgentState): void {
    this.transcriptNotice.hidden = !this.transcriptSaveFailed;
    const signingIn = !this.signInBar.hidden;
    const connStatus = deriveConnectionStatus({
      ready: s.ready,
      starting: this.connection.starting,
      pendingPrompt: Boolean(this.connection.pendingPrompt),
      authenticating:
        signingIn ||
        Boolean((s.authChoice && !s.ready) || s.elicitations.length > 0 || s.terminalAuth !== null),
      error: signingIn ? "" : s.error,
      agentName: this.identity.name,
    });
    this.element.dataset.connectionStatus = connStatus.phase;
    this.connectionBadge.dataset.status = connStatus.phase;
    this.connectionBadge.title = connStatus.summary;
    // Dormant ("idle") restored chats show no "Connect" prompt; active phases announce via aria-live.
    const showBadge = connStatus.phase !== "idle";
    this.connectionBadge.hidden = !showBadge;
    this.connectionBadge.textContent = showBadge ? connStatus.label : "";

    this.start.textContent = UI_STRINGS.agent.retry;
    this.start.disabled = this.connection.starting;
    this.start.hidden = this.connection.starting || !s.error;

    if (s.error && !signingIn) {
      const diagnostic = classifyAcpError(s.error, this.identity.name);
      const settingsAction = this.resolveSettingsAction();
      const settingsLabel =
        this.identity.agentId === "hilo-local-acp" ? "Open Agent Settings" : "Open External Agents";
      this.error.textContent = "";
      this.status.hidden = true;
      this.connectionDiagnostic.render(diagnostic, {
        retryButton: this.start,
        ...(this.canSignOut() ? { onReauthenticate: () => this.reauthenticate() } : {}),
        ...(settingsAction ? { onOpenSettings: settingsAction, settingsLabel } : {}),
      });
    } else {
      this.connectionDiagnostic.clear(this.status, this.start);
      // No Connect step: a dormant chat reconnects by itself.
      this.error.textContent = signingIn
        ? ""
        : (this.connection.pendingPrompt ? UI_STRINGS.agent.pendingPrompt : "") ||
          (s.interruptedResponse && s.reconcilableIntents.length === 0
            ? UI_STRINGS.agent.interruptedResponse
            : "");
      this.status.hidden = !this.error.textContent;
    }

    this.busyMark.hidden =
      signingIn || (!s.busy && !this.connection.starting && !this.connection.pendingPrompt);
    this.options.update(s.options, !s.ready || s.busy || !this.connection.handle?.setOption);
    this.showElapsed(s);
    // Nothing said yet: a roomy composer in the middle; afterwards a compact one at the bottom.
    const started =
      s.messages.length +
        s.plan.length +
        s.tools.length +
        s.permissions.length +
        s.elicitations.length +
        s.restoredProposals.length +
        s.reconcilableIntents.length >
        0 || s.terminalAuth !== null;
    this.element.dataset.mode = started ? "chat" : "empty";
    this.composer.update({
      started,
      busy: s.busy,
      canCancel: s.ready,
      pendingLabel: this.connection.pendingPrompt ? UI_STRINGS.agent.pendingPrompt : "",
    });
  }
  /** While the agent works, how long it has been at it; it ticks once a second. */
  private showElapsed(s: AgentState): void {
    const turn = s.turn;
    if (!s.busy || !turn || turn.endedAt !== undefined) {
      clearInterval(this.tick);
      this.tick = undefined;
      this.busyTime.textContent = "";
      return;
    }
    const show = () => {
      this.busyTime.textContent = formatDuration(Date.now() - turn.startedAt);
    };
    show();
    this.tick ??= setInterval(show, 1000);
  }
  /**
   * Signing in, at the bottom above the composer, not in the conversation: the choice of method,
   * the agent's prompts (a code to type, the wait) and the terminal login. While it shows, the
   * status line and the busy mark make way.
   */
  private renderSignIn(s: AgentState): void {
    const doc = this.element.ownerDocument;
    const prompts = authenticationCards(doc, this.store, this.connection.handle, (action) =>
      this.run(action),
    );
    const settingsAction = this.resolveSettingsAction();
    const choice =
      s.authChoice && !s.ready
        ? authChoiceCard(
            doc,
            this.identity.name,
            s.authChoice,
            (methodId) => {
              this.store.chose();
              this.connection.runCurrent((handle) => handle.chooseAuth?.(methodId));
            },
            settingsAction ? { openSettings: settingsAction } : undefined,
          )
        : null;
    const bar = [
      ...(choice ? [choice] : []),
      ...prompts,
      ...(s.terminalAuth ? [this.login.element] : []),
    ];
    const same =
      bar.length === this.signInBar.children.length &&
      bar.every((node, index) => this.signInBar.children[index] === node);
    if (!same) this.signInBar.replaceChildren(...bar);
    this.signInBar.hidden = bar.length === 0;
    this.login.render(s.terminalAuth);
  }
  /**
   * Opens the sign-in page of each new request by itself: the user chose to connect, and the Host
   * opens only the address it kept for that request, on a host it approved. A failure leaves the
   * card with its button.
   */
  private openSignInPages(): void {
    const handle = this.connection.handle;
    if (!handle?.elicit) return;
    for (const request of this.store.getState().elicitations) {
      if (request.accepted || this.signInOpened.has(request.id)) continue;
      this.signInOpened.add(request.id);
      const elicit = handle.elicit(request.id, "accept");
      void elicit
        .then(() => this.store.answeredElicitation(request.id, "accept"))
        .catch(() => undefined);
    }
  }
  /** The panel was closed for good: its saved conversation is deleted too. */
  discard(): void {
    this.keeper?.discard();
  }
  restoreScroll(): void {
    this.scroll.restore();
  }
  flushTranscript(): Promise<void> | undefined {
    if (!this.keeper) return;
    this.store.flush();
    return this.keeper.flush();
  }
  destroy(): void {
    this.disposed = true;
    this.messageQueue.dispose();
    this.store.flush();
    void this.keeper?.close();
    clearInterval(this.tick);
    this.conversation.dispose();
    this.scroll.destroy();
    this.options.close();
    this.login.dispose();
    this.connection.dispose();
    this.unsubscribe();
    this.stopDensityWatch?.();
    this.composer.destroy();
    this.store.dispose();
    this.element.remove();
  }
}
