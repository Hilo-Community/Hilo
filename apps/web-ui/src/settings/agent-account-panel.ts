import type { InstalledAgent } from "./agent-registry.js";

export interface AccountPreferences {
  mode: "auto" | "apiKey" | "account" | "offline";
  provider: string | null;
  methodId: string | null;
  extraAllowedHosts: string[];
}
export interface AgentAccountStatus {
  preferences: AccountPreferences;
  providers: { id: string; name: string; keySaved: boolean }[];
  authMethods: {
    id: string;
    name: string;
    type?: string | null;
    _meta?: Record<string, unknown>;
  }[];
  knownProfile: boolean;
  runtimeNotes?: string[];
  netguardCanStart?: boolean;
}
export interface AgentAccountHost {
  status(agentId: string): Promise<AgentAccountStatus>;
  startNetguard?(): Promise<void>;
  setKey(provider: string, key: string | null): Promise<void>;
  testKey?(provider: string): Promise<void>;
  save(agentId: string, preferences: AccountPreferences): Promise<void>;
  signOut(agentId: string): Promise<void>;
}

function errorMessage(error: unknown): string {
  if (error instanceof Error) return error.message;
  return typeof error === "string" && error ? error : String(error);
}

/**
 * Independent DOM boundary for Host-mediated provider API keys and network mode.
 * API keys exist only transiently in `<input type="password">` elements, never in a JS store,
 * and are wiped immediately upon submission or disposal.
 */
export class AgentAccountPanel {
  readonly element: HTMLElement;
  private readonly content: HTMLElement;
  private readonly notice: HTMLElement;
  private disposed = false;
  private busy = false;

  constructor(
    doc: Document,
    private readonly host: AgentAccountHost,
    private readonly agent: InstalledAgent,
    private readonly onClose: () => void,
    private readonly onMutated?: () => void,
  ) {
    this.element = doc.createElement("section");
    this.element.className = "hilo-agent-account";
    this.element.setAttribute("aria-label", `${agent.name} account`);
    this.content = doc.createElement("div");
    this.content.className = "hilo-agent-account-body";
    this.notice = doc.createElement("p");
    this.notice.className = "hilo-agent-account-notice";
    this.notice.setAttribute("role", "status");
    this.element.append(this.content, this.notice);
    void this.load();
  }

  dispose(): void {
    this.disposed = true;
    this.clearSecretInputs();
    this.element.remove();
  }

  /** Reloads account status when another card mutates a shared provider key. */
  reload(): void {
    if (this.disposed || this.busy || this.hasTypedSecret()) return;
    void this.load(true);
  }

  private clearSecretInputs(): void {
    for (const input of this.element.querySelectorAll<HTMLInputElement>('input[type="password"]'))
      input.value = "";
  }

  private hasTypedSecret(): boolean {
    for (const input of this.element.querySelectorAll<HTMLInputElement>('input[type="password"]'))
      if (input.value.length > 0) return true;
    return false;
  }

  private setNotice(text: string, tone: "info" | "pending" | "success" | "error" = "info"): void {
    this.notice.textContent = text;
    if (text) this.notice.dataset.tone = tone;
    else delete this.notice.dataset.tone;
    this.notice.setAttribute("role", tone === "error" ? "alert" : "status");
    if (text && (tone === "error" || tone === "success"))
      this.notice.scrollIntoView?.({ block: "nearest" });
  }

  private async load(preserveNotice = false): Promise<void> {
    if (!preserveNotice) this.setNotice("Loading account…", "pending");
    try {
      const status = await this.host.status(this.agent.agentId);
      if (this.disposed) return;
      this.render(status);
      if (!preserveNotice) this.setNotice("");
    } catch (error) {
      if (!this.disposed) this.setNotice(errorMessage(error), "error");
    }
  }

  private run(action: () => Promise<string>, pendingMessage?: string): void {
    if (this.busy || this.disposed) return;
    this.busy = true;
    this.element.setAttribute("aria-busy", "true");
    if (pendingMessage) this.setNotice(pendingMessage, "pending");
    for (const button of this.element.querySelectorAll<HTMLButtonElement>("button"))
      button.disabled = true;
    void action()
      .then(async (doneMessage) => {
        await this.load(true);
        if (!this.disposed) {
          this.setNotice(doneMessage, "success");
          this.onMutated?.();
        }
      })
      .catch((error: unknown) => {
        if (!this.disposed) this.setNotice(errorMessage(error), "error");
      })
      .finally(() => {
        this.busy = false;
        if (!this.disposed) {
          this.element.setAttribute("aria-busy", "false");
          for (const button of this.element.querySelectorAll<HTMLButtonElement>("button"))
            button.disabled = false;
        }
      });
  }

  private actionButton(
    label: string,
    action: () => Promise<string>,
    options: { ariaLabel?: string; ghost?: boolean; pressed?: boolean; pending?: string } = {},
  ): HTMLButtonElement {
    const button = this.element.ownerDocument.createElement("button");
    button.type = "button";
    button.textContent = label;
    if (options.ariaLabel) button.setAttribute("aria-label", options.ariaLabel);
    if (options.ghost) button.className = "hilo-registry-ghost";
    if (options.pressed !== undefined) button.setAttribute("aria-pressed", String(options.pressed));
    button.addEventListener("click", () => this.run(action, options.pending));
    return button;
  }

  private render(status: AgentAccountStatus): void {
    const doc = this.element.ownerDocument;
    const firstProvider = status.providers[0];
    const activeProviderId = status.preferences.provider ?? firstProvider?.id ?? null;
    const activeProvider =
      status.providers.find((provider) => provider.id === activeProviderId) ?? null;

    const heading = doc.createElement("h4");
    heading.textContent = "Account & network access";

    const modeSummary = doc.createElement("p");
    modeSummary.className = "hilo-agent-account-mode";
    const providerSuffix = activeProvider ? ` (${activeProvider.name})` : "";
    switch (status.preferences.mode) {
      case "offline":
        modeSummary.textContent = "Selected mode: Offline — network and credentials are off.";
        break;
      case "apiKey":
        modeSummary.textContent = `Selected mode: Host-mediated API key${providerSuffix}.`;
        break;
      case "account":
        modeSummary.textContent =
          "Selected mode: Provider account — forward HTTP CONNECT proxy is disabled; save an API key or switch to Offline mode.";
        break;
      case "auto":
        modeSummary.textContent = `Selected mode: Automatic${providerSuffix}.`;
        break;
    }

    const children: HTMLElement[] = [heading, modeSummary];
    const startNetguard = status.netguardCanStart ? this.host.startNetguard : undefined;
    const appendNetguardWarning = (text: string): void => {
      const box = doc.createElement("div");
      box.className = "hilo-agent-account-warning";
      const message = doc.createElement("p");
      message.textContent = text;
      const actions = doc.createElement("div");
      actions.className = "hilo-registry-actions";
      actions.append(
        this.actionButton(
          "Start hilo-netguard",
          async () => {
            await startNetguard?.call(this.host);
            return "Windows sandbox network service (hilo-netguard) is running.";
          },
          {
            ariaLabel: "Start hilo-netguard service",
            pending: "Starting hilo-netguard (administrator permission required)…",
          },
        ),
      );
      box.append(message, actions);
      children.push(box);
    };

    let netguardButtonPlaced = false;
    for (const text of status.runtimeNotes ?? []) {
      if (startNetguard && !netguardButtonPlaced && text.includes("hilo-netguard")) {
        netguardButtonPlaced = true;
        appendNetguardWarning(text);
        continue;
      }
      const note = doc.createElement("p");
      note.className = "hilo-agent-account-warning";
      note.textContent = text;
      children.push(note);
    }
    if (startNetguard && !netguardButtonPlaced) {
      appendNetguardWarning(
        "Windows sandbox network service (hilo-netguard) is not running: API keys can be verified and saved here, but starting an online sandboxed agent session requires hilo-netguard (or Offline mode).",
      );
    }

    const savePreferences = (patch: Partial<AccountPreferences>) =>
      this.host.save(this.agent.agentId, { ...status.preferences, ...patch });

    const modeActions = doc.createElement("div");
    modeActions.className = "hilo-registry-actions";
    modeActions.append(
      this.actionButton(
        "Use automatic mode",
        async () => {
          await savePreferences({ mode: "auto", methodId: null });
          return "Switched to automatic mode.";
        },
        { pressed: status.preferences.mode === "auto" },
      ),
      this.actionButton(
        "Use offline mode",
        async () => {
          await savePreferences({ mode: "offline", methodId: null });
          return "Switched to offline mode.";
        },
        { pressed: status.preferences.mode === "offline" },
      ),
    );
    const close = doc.createElement("button");
    close.type = "button";
    close.textContent = "Close";
    close.addEventListener("click", () => this.onClose());
    modeActions.append(close);
    children.push(modeActions);

    if (status.providers.length > 0) {
      const securityNote = doc.createElement("p");
      securityNote.textContent =
        "Keys stay in your OS credential store and are injected at L7 by the Host gateway — never exposed to the sandboxed agent. Shared by agents using the same provider.";
      children.push(securityNote);

      for (const provider of status.providers) {
        const group = doc.createElement("div");
        group.className = "hilo-agent-account-provider";
        group.dataset.provider = provider.id;

        const isActiveKey =
          provider.keySaved &&
          activeProviderId === provider.id &&
          (status.preferences.mode === "apiKey" || status.preferences.mode === "auto");
        const stateText = provider.keySaved
          ? isActiveKey
            ? " · Saved in OS credential store (active)"
            : " · Saved in OS credential store"
          : "";

        const label = doc.createElement("label");
        label.textContent = `${provider.name} API key${stateText}`;
        const input = doc.createElement("input");
        input.type = "password";
        input.autocomplete = "off";
        input.spellcheck = false;
        input.placeholder = `Paste ${provider.name} API key or token…`;
        input.setAttribute("aria-label", `${provider.name} API key`);
        label.append(input);

        const testingMessage = `Testing connection to ${provider.name}…`;
        const saveKey = async () => {
          const secret = input.value.trim();
          input.value = "";
          if (!secret) throw new Error("Enter an API key.");
          if (/[\r\n\0]/.test(secret)) throw new Error("API key contains invalid characters.");
          await this.host.setKey(provider.id, secret);
          await savePreferences({ mode: "apiKey", provider: provider.id, methodId: null });
          return `Connection verified · ${provider.name} API key saved in OS credential store.`;
        };
        input.addEventListener("keydown", (event) => {
          if (event.key === "Enter") {
            event.preventDefault();
            this.run(saveKey, testingMessage);
          }
        });

        const providerActions = doc.createElement("div");
        providerActions.className = "hilo-registry-actions";
        providerActions.append(
          this.actionButton("Save API key", saveKey, {
            ariaLabel: `Save ${provider.name} API key`,
            pending: testingMessage,
          }),
        );
        if (provider.keySaved) {
          providerActions.append(
            this.actionButton(
              `Use ${provider.name} key`,
              async () => {
                await savePreferences({ mode: "apiKey", provider: provider.id, methodId: null });
                return `Using ${provider.name} API key.`;
              },
              {
                pressed: status.preferences.mode === "apiKey" && activeProviderId === provider.id,
              },
            ),
          );
          const testKey = this.host.testKey;
          if (testKey) {
            providerActions.append(
              this.actionButton(
                "Test connection",
                async () => {
                  await testKey.call(this.host, provider.id);
                  return `Connection verified · ${provider.name} API key is valid.`;
                },
                {
                  ariaLabel: `Test ${provider.name} API key`,
                  pending: testingMessage,
                },
              ),
            );
          }
          providerActions.append(
            this.actionButton(
              `Remove ${provider.name} key`,
              async () => {
                await this.host.setKey(provider.id, null);
                if (status.preferences.mode === "apiKey" && activeProviderId === provider.id)
                  await savePreferences({ mode: "auto", provider: null, methodId: null });
                return `${provider.name} API key removed.`;
              },
              { ghost: true },
            ),
          );
        }
        group.append(label, providerActions);
        children.push(group);
      }
    } else if (!status.knownProfile) {
      const unknownNote = doc.createElement("p");
      unknownNote.textContent =
        "This agent has no reviewed Host-mediated provider profile. Only Offline mode is available while the forward HTTP CONNECT proxy is disabled.";
      children.push(unknownNote);
    }

    this.content.replaceChildren(...children);
  }
}

/**
 * Unlink confirmation: asks before removing anything and says what goes (the agent's saved
 * sign-in and any saved provider API key shared across agents of that provider).
 */
export class AgentUnlinkPanel {
  readonly element: HTMLElement;
  private readonly content: HTMLElement;
  private readonly notice: HTMLElement;
  private disposed = false;
  private busy = false;
  constructor(
    doc: Document,
    private readonly host: AgentAccountHost,
    private readonly agent: InstalledAgent,
    private readonly onClose: () => void,
    private readonly onMutated?: () => void,
  ) {
    this.element = doc.createElement("section");
    this.element.className = "hilo-agent-account";
    this.element.setAttribute("aria-label", `Unlink ${agent.name}`);
    this.content = doc.createElement("div");
    this.notice = doc.createElement("p");
    this.notice.className = "hilo-agent-account-notice";
    this.notice.setAttribute("role", "status");
    this.element.append(this.content, this.notice);
    void this.load();
  }
  dispose(): void {
    this.disposed = true;
    this.element.remove();
  }
  private async load(): Promise<void> {
    try {
      const status = await this.host.status(this.agent.agentId);
      if (!this.disposed) this.render(status);
    } catch (error) {
      if (!this.disposed) this.notice.textContent = String(error);
    }
  }
  private render(status: AgentAccountStatus): void {
    const doc = this.element.ownerDocument;
    const saved = status.providers.filter((provider) => provider.keySaved);
    const explanation = doc.createElement("p");
    const parts = [`Signs ${this.agent.name} out and removes its saved sign-in.`];
    for (const provider of saved)
      parts.push(
        `Also removes the saved ${provider.name} API key, which every agent that uses ${provider.name} shares.`,
      );
    parts.push("The next time you connect, you will be asked to sign in again.");
    explanation.textContent = parts.join(" ");
    const actions = doc.createElement("div");
    actions.className = "hilo-registry-actions";
    const confirm = doc.createElement("button");
    confirm.type = "button";
    confirm.textContent = "Unlink";
    confirm.className = "hilo-registry-ghost";
    confirm.addEventListener("click", () => this.unlink(saved.map((provider) => provider.id)));
    const cancel = doc.createElement("button");
    cancel.type = "button";
    cancel.textContent = "Cancel";
    cancel.addEventListener("click", () => this.onClose());
    actions.append(confirm, cancel);
    this.content.replaceChildren(explanation, actions);
  }
  private unlink(savedKeys: string[]): void {
    if (this.busy || this.disposed) return;
    this.busy = true;
    for (const button of this.element.querySelectorAll<HTMLButtonElement>("button"))
      button.disabled = true;
    this.notice.textContent = "Unlinking…";
    void (async () => {
      // Sessions of this agent stop first, then the saved sign-in and keys go.
      await this.host.signOut(this.agent.agentId);
      for (const provider of savedKeys) await this.host.setKey(provider, null);
    })()
      .then(() => {
        if (this.disposed) return;
        this.notice.textContent = `Unlinked. Connect ${this.agent.name} again to sign in.`;
        for (const button of this.element.querySelectorAll("button")) button.remove();
        this.onMutated?.();
      })
      .catch((error: unknown) => {
        if (this.disposed) return;
        this.notice.textContent = String(error);
        for (const button of this.element.querySelectorAll<HTMLButtonElement>("button"))
          button.disabled = false;
      })
      .finally(() => {
        this.busy = false;
      });
  }
}
