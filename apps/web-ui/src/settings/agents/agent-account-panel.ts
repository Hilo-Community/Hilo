import { redactDiagnosticText } from "../../agent/tools/diagnostics.js";
import { textInput } from "../../ui/text-input.js";
import { Picker } from "../controls.js";
import { PanelNotices } from "../notice.js";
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
  codexAccountAvailable?: boolean;
}
export interface AgentAccountHost {
  status(agentId: string): Promise<AgentAccountStatus>;
  startNetguard?(): Promise<void>;
  setKey(provider: string, key: string | null): Promise<void>;
  openLink?(url: string): Promise<void>;
  save(agentId: string, preferences: AccountPreferences): Promise<void>;
  signOut(agentId: string): Promise<void>;
}

// Only fixed, public help URLs. Registry text and input values never enter the link.
const PROVIDER_HELP = new Map([
  [
    "github",
    "https://docs.github.com/en/copilot/how-tos/copilot-cli/set-up-copilot-cli/authenticate-copilot-cli",
  ],
  ["openai", "https://help.openai.com/en/articles/4936850-where-do-i-find-my-openai-api-key"],
  ["anthropic", "https://platform.claude.com/docs/en/get-api-key"],
  ["google", "https://ai.google.dev/gemini-api/docs/api-key"],
  ["xai", "https://console.x.ai/"],
  ["qwen", "https://www.alibabacloud.com/help/en/model-studio/get-api-key"],
  ["bob", "https://bob.ibm.com/docs/shell/account/api-keys"],
  ["cline", "https://app.cline.bot/"],
  ["cursor", "https://cursor.com/dashboard"],
  ["factory", "https://app.factory.ai/"],
  ["kilo", "https://kilo.ai/docs/gateway/authentication"],
  ["moonshot", "https://platform.moonshot.ai/"],
  ["kiro", "https://kiro.dev/docs/getting-started/authentication/"],
  ["minimax", "https://platform.minimax.io/"],
  [
    "mistral",
    "https://docs.mistral.ai/getting-started/quickstarts/studio/activate-and-generate-api-key",
  ],
  ["meta", "https://dev.meta.ai/"],
]);

function errorMessage(error: unknown): string {
  const raw =
    error instanceof Error
      ? error.message
      : typeof error === "string" && error
        ? error
        : String(error);
  return redactDiagnosticText(raw);
}

interface AccountReadiness {
  readonly phase:
    | "ready"
    | "ready-offline"
    | "account-signin"
    | "signin-or-key"
    | "key-required"
    | "service-required"
    | "offline-only"
    | "action-required";
  readonly badge: string;
  readonly detail: string;
}

function deriveAccountReadiness(
  status: AgentAccountStatus,
  activeProvider: { id: string; name: string; keySaved: boolean } | null,
): AccountReadiness {
  if (status.netguardCanStart && status.preferences.mode !== "offline") {
    return {
      phase: "service-required",
      badge: "Service required",
      detail:
        "Start hilo-netguard or switch to Offline mode before launching an online sandboxed session.",
    };
  }
  if (status.preferences.mode === "offline") {
    return {
      phase: "ready-offline",
      badge: "Ready · Offline",
      detail: "Runs in a read-only sandbox with network and credentials turned off.",
    };
  }
  if (status.preferences.mode === "account") {
    if (status.codexAccountAvailable) {
      return {
        phase: "account-signin",
        badge: "Sign in on connect",
        detail: "Open a new chat below to sign in with a device code.",
      };
    }
    return {
      phase: "action-required",
      badge: "Mode unavailable",
      detail: "Select Automatic or Offline, or paste a provider API key below.",
    };
  }
  if (activeProvider?.keySaved || status.providers.some((provider) => provider.keySaved)) {
    return {
      phase: "ready",
      badge: "Ready",
      detail: "Credentials saved in OS keyring. Click Open below to start a chat.",
    };
  }
  if (status.codexAccountAvailable || status.authMethods.length > 0) {
    return {
      phase: "signin-or-key",
      badge: "Sign in or API key",
      detail: "Sign in when connecting in chat, or paste a provider API key below.",
    };
  }
  if (status.providers.length > 0) {
    return {
      phase: "key-required",
      badge: "API key required",
      detail: "Paste a provider API key below to verify and save it automatically.",
    };
  }
  if (!status.knownProfile) {
    return {
      phase: "offline-only",
      badge: "Offline only",
      detail: "Switch Connection mode to Offline to run without a Host provider profile.",
    };
  }
  return {
    phase: "ready",
    badge: "Ready",
    detail: "Ready to open a sandboxed chat session.",
  };
}

/**
 * Independent DOM boundary for Host-mediated provider API keys and network mode.
 * API keys exist only transiently in `<input type="password">` elements, never in a JS store,
 * and are wiped immediately upon submission or disposal.
 */
export class AgentAccountPanel {
  readonly readyToDisplay: Promise<void>;
  readonly element: HTMLElement;
  private readonly content: HTMLElement;
  private readonly notice: HTMLElement;
  private readonly notices = new PanelNotices();
  private disposed = false;
  private pendingTimer?: ReturnType<typeof setTimeout>;
  private busy = false;
  private picker?: Picker<string>;
  private readonly timers = new Map<HTMLInputElement, ReturnType<typeof setTimeout>>();
  private readonly ready = new Map<HTMLInputElement, () => void>();
  private revision = 0;
  private refreshPending = false;

  constructor(
    doc: Document,
    private readonly host: AgentAccountHost,
    private readonly agent: InstalledAgent,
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
    this.readyToDisplay = this.load();
  }

  dispose(): void {
    this.disposed = true;
    this.notices.clear();
    clearTimeout(this.pendingTimer);
    this.picker?.close();
    for (const timer of this.timers.values()) clearTimeout(timer);
    this.timers.clear();
    this.ready.clear();
    this.clearSecretInputs();
    this.element.remove();
  }

  /** Reloads account status when another card mutates a shared provider key. */
  reload(): void {
    if (this.disposed) return;
    if (this.busy || this.hasTypedSecret()) {
      this.refreshPending = true;
      return;
    }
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

  private setNotice(text: string, tone: "info" | "pending" | "error" = "info"): void {
    clearTimeout(this.pendingTimer);
    this.notices.cancel(this.notice);
    this.notice.textContent = text;
    if (text && tone !== "pending") this.notices.schedule(this.notice, () => this.setNotice(""));
    if (text) this.notice.dataset.tone = tone;
    else delete this.notice.dataset.tone;
    this.notice.setAttribute("role", tone === "error" ? "alert" : "status");
  }

  private async load(preserveNotice = false): Promise<void> {
    const revision = ++this.revision;
    if (!preserveNotice) this.setNotice("Loading account…", "pending");
    try {
      const status = await this.host.status(this.agent.agentId);
      if (this.disposed || revision !== this.revision) return;
      if (this.hasTypedSecret()) {
        this.refreshPending = true;
        return;
      }
      this.refreshPending = false;
      this.picker?.close();
      this.render(status);
      if (!preserveNotice) this.setNotice("");
    } catch (error) {
      if (!this.disposed) this.setNotice(errorMessage(error), "error");
    }
  }

  private run(action: () => Promise<void>, pendingMessage?: string, source?: HTMLElement): void {
    if (this.busy || this.disposed) return;
    this.busy = true;
    this.revision++;
    this.element.setAttribute("aria-busy", "true");
    const section =
      source?.closest("[data-provider]") ??
      this.content.querySelector(".hilo-agent-account-network");
    (section ?? this.element).append(this.notice);
    this.setNotice("");
    if (pendingMessage) {
      this.pendingTimer = setTimeout(() => this.setNotice(pendingMessage, "pending"), 180);
    }
    const buttons = this.element.querySelectorAll<HTMLButtonElement>("button:enabled");
    for (const button of buttons) button.disabled = true;
    void action()
      .then(async () => {
        if (this.disposed) return;
        this.setNotice("");
        await this.load(true);
        if (!this.disposed) this.onMutated?.();
      })
      .catch((error: unknown) => {
        if (this.disposed) return;
        this.setNotice(errorMessage(error), "error");
      })
      .finally(() => {
        this.busy = false;
        if (!this.disposed) {
          this.element.setAttribute("aria-busy", "false");
          for (const button of buttons) button.disabled = false;
          const next = this.ready.values().next().value;
          if (next) next();
          else if (this.refreshPending && !this.hasTypedSecret()) this.reload();
        }
      });
  }

  private bindAutosave(input: HTMLInputElement, save: () => Promise<void>, pending: string): void {
    // Queue fields, never copies of their secrets. A later edit supersedes any queued save.
    const cancel = () => {
      clearTimeout(this.timers.get(input));
      this.timers.delete(input);
      this.ready.delete(input);
    };
    const submit = () => {
      cancel();
      if (this.disposed || !input.value.trim()) return;
      if (this.busy) this.ready.set(input, submit);
      else this.run(save, pending, input);
    };
    input.addEventListener("input", (event) => {
      cancel();
      if (this.notice.dataset.tone === "error" && this.notice.parentElement?.contains(input)) {
        this.setNotice("");
      }
      if ((event as InputEvent).isComposing) return;
      if (!input.value.trim()) {
        input.value = "";
        if (this.refreshPending) this.reload();
        return;
      }
      const { inputType } = event as InputEvent;
      if (
        inputType === "insertFromPaste" ||
        inputType === "insertReplacementText" ||
        inputType === "insertFromDrop"
      ) {
        submit();
      } else {
        this.timers.set(input, setTimeout(submit, 900));
      }
    });
    input.addEventListener("keydown", (event) => {
      if (event.key === "Enter" && !event.isComposing) {
        event.preventDefault();
        submit();
      }
    });
  }

  private providerDescription(id: string, name: string): HTMLElement {
    const doc = this.element.ownerDocument;
    const description = doc.createElement("p");
    const credential =
      id === "github"
        ? "GitHub token"
        : id === "google"
          ? "Google AI Studio key"
          : `${name} API key`;
    const url = PROVIDER_HELP.get(id);
    description.append("Use your ");
    if (url) {
      const link = doc.createElement("a");
      link.href = url;
      link.textContent = credential;
      link.target = "_blank";
      link.rel = "noopener noreferrer";
      link.addEventListener("click", (event) => {
        if (!this.host.openLink) return;
        event.preventDefault();
        void this.host.openLink(url).catch((error: unknown) => {
          if (this.disposed) return;
          description.parentElement?.append(this.notice);
          this.setNotice(errorMessage(error), "error");
        });
      });
      description.append(link);
    } else {
      description.append(credential);
    }
    const models = id === "anthropic" ? "Claude" : id === "google" ? "Gemini" : name;
    description.append(
      id === "github"
        ? ` to connect ${this.agent.name} to GitHub.`
        : ` to access ${models} models.`,
    );
    return description;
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
        modeSummary.textContent = status.codexAccountAvailable
          ? "Selected mode: ChatGPT account. Open Codex to sign in with a device code."
          : "Selected mode: Provider account is unavailable for this agent. Select API key or Offline.";
        break;
      case "auto":
        modeSummary.textContent = `Selected mode: Automatic${providerSuffix}.`;
        break;
    }

    const modeRow = doc.createElement("div");
    modeRow.className = "hilo-agent-account-row";
    const network = doc.createElement("section");
    network.className = "hilo-agent-account-network";
    const readinessInfo = deriveAccountReadiness(status, activeProvider);
    const readiness = doc.createElement("div");
    readiness.className = "hilo-agent-account-readiness";
    readiness.dataset.status = readinessInfo.phase;
    readiness.setAttribute("aria-live", "polite");
    const readinessBadge = doc.createElement("span");
    readinessBadge.className = "hilo-agent-account-badge";
    readinessBadge.dataset.status = readinessInfo.phase;
    readinessBadge.textContent = readinessInfo.badge;
    const readinessDetail = doc.createElement("span");
    readinessDetail.className = "hilo-agent-account-readiness-text";
    readinessDetail.textContent = readinessInfo.detail;
    readiness.append(readinessBadge, readinessDetail);
    network.append(heading, readiness);
    const children: HTMLElement[] = [network];
    const startNetguard = status.netguardCanStart ? this.host.startNetguard : undefined;
    const appendNetguardWarning = (text: string): void => {
      const box = doc.createElement("div");
      box.className = "hilo-agent-account-warning";
      const message = doc.createElement("p");
      message.textContent = text;
      const actions = doc.createElement("div");
      actions.className = "hilo-registry-actions";
      const start = doc.createElement("button");
      start.type = "button";
      start.textContent = "Start hilo-netguard";
      start.setAttribute("aria-label", "Start hilo-netguard service");
      start.addEventListener("click", () =>
        this.run(async () => {
          await startNetguard?.call(this.host);
        }, "Starting hilo-netguard (administrator permission required)…"),
      );
      actions.append(start);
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

    modeSummary.id = `account-mode-${this.agent.id}`;
    const current = {
      auto: "Automatic",
      offline: "Offline",
      apiKey: "API key",
      account: status.codexAccountAvailable ? "ChatGPT account" : "Provider account",
    }[status.preferences.mode];
    const picker = new Picker<string>(doc, {
      label: "Network mode",
      labelId: modeSummary.id,
      current,
      values: status.codexAccountAvailable
        ? ["Automatic", "ChatGPT account", "Offline"]
        : ["Automatic", "Offline"],
      onChoose: (value) => {
        this.run(async () => {
          let mode: AccountPreferences["mode"] = "auto";
          if (value === "Offline") mode = "offline";
          if (value === "ChatGPT account") mode = "account";
          try {
            await savePreferences({
              mode,
              methodId: null,
            });
          } catch (error) {
            picker.setValue(current);
            throw error;
          }
        });
      },
    });
    this.picker = picker;
    const modeLabel = doc.createElement("span");
    modeLabel.textContent = "Connection mode";
    modeRow.append(modeLabel, picker.element);
    network.append(modeSummary, modeRow);

    if (status.providers.length > 0) {
      const securityNote = doc.createElement("p");
      securityNote.textContent =
        "Keys are verified and saved automatically in your OS credential store. Agents share access by provider.";
      securityNote.className = "hilo-agent-account-security";
      network.append(securityNote);

      for (const provider of status.providers) {
        const group = doc.createElement("section");
        group.className = "hilo-agent-account-provider";
        group.dataset.provider = provider.id;
        const title = doc.createElement("h4");
        title.textContent = `${provider.name} API Key`;
        group.append(title, this.providerDescription(provider.id, provider.name));

        const isActiveKey =
          provider.keySaved &&
          activeProviderId === provider.id &&
          (status.preferences.mode === "apiKey" || status.preferences.mode === "auto");
        const row = doc.createElement("div");
        row.className = "hilo-agent-account-row";
        const label = doc.createElement("label");
        label.textContent = "API Key";
        if (provider.keySaved) {
          const badge = doc.createElement("span");
          badge.className = "hilo-agent-account-badge";
          badge.textContent = isActiveKey ? "Active" : "Saved";
          title.append(badge);
        }
        const input = textInput(doc);
        input.classList.add("hilo-field", "hilo-field--inline");
        input.type = "password";
        input.autocomplete = "off";
        input.placeholder = provider.id === "github" ? "Enter GitHub token" : "Enter API key";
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
        };
        this.bindAutosave(input, saveKey, testingMessage);
        row.append(label);
        group.append(row);
        children.push(group);
      }
    } else if (!status.knownProfile) {
      const unknownNote = doc.createElement("p");
      unknownNote.textContent =
        "This agent has no reviewed Host-mediated provider profile. Only Offline mode is available while the forward HTTP CONNECT proxy is disabled.";
      children.push(unknownNote);
    }

    // Keep verification feedback with its card when saving refreshes the account.
    const providerId = this.notice.parentElement?.dataset.provider;
    const target = children.find((child) => providerId && child.dataset.provider === providerId);
    (target ?? network).append(this.notice);
    this.content.replaceChildren(...children);
  }
}

/**
 * Unlink confirmation: asks before removing anything and says what goes (the agent's saved
 * sign-in and any saved provider API key shared across agents of that provider).
 */
export class AgentUnlinkPanel {
  readonly readyToDisplay: Promise<void>;
  readonly element: HTMLElement;
  private readonly content: HTMLElement;
  private readonly notice: HTMLElement;
  private readonly notices = new PanelNotices();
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
    this.element.setAttribute("aria-label", `Disconnect ${agent.name}`);
    this.content = doc.createElement("div");
    this.notice = doc.createElement("p");
    this.notice.className = "hilo-agent-account-notice";
    this.notice.setAttribute("role", "status");
    this.element.append(this.content, this.notice);
    this.readyToDisplay = this.load();
  }
  dispose(): void {
    this.disposed = true;
    this.notices.clear();
    this.element.remove();
  }
  private async load(): Promise<void> {
    try {
      const status = await this.host.status(this.agent.agentId);
      if (!this.disposed) this.render(status);
    } catch (error) {
      if (!this.disposed) this.notices.show(this.notice, errorMessage(error));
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
    confirm.textContent = "Disconnect";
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
    this.notices.show(this.notice, "Disconnecting…", true);
    void (async () => {
      // Sessions of this agent stop first, then the saved sign-in and keys go.
      await this.host.signOut(this.agent.agentId);
      for (const provider of savedKeys) await this.host.setKey(provider, null);
    })()
      .then(() => {
        if (this.disposed) return;
        this.notices.show(
          this.notice,
          `Disconnected. Connect ${this.agent.name} again to sign in.`,
        );
        for (const button of this.element.querySelectorAll("button")) button.remove();
        this.onMutated?.();
      })
      .catch((error: unknown) => {
        if (this.disposed) return;
        this.notices.show(this.notice, errorMessage(error));
        for (const button of this.element.querySelectorAll<HTMLButtonElement>("button"))
          button.disabled = false;
      })
      .finally(() => {
        this.busy = false;
      });
  }
}
