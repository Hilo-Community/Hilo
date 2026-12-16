import { Picker, card, row, toggle } from "../controls.js";

export interface InlineCompletionSettings {
  enabled: boolean;
  /** `null`: the largest local model that fits in memory. */
  modelId: string | null;
  /** `null`: the largest local chat model that fits in memory. */
  chatModelId?: string | null;
  /** `null`: the largest local tool-calling ACP model that fits in memory. */
  acpModelId?: string | null;
}

export interface LocalModelOption {
  id: string;
  name: string;
  modelName?: string;
  installed: boolean;
  fitsInMemory: boolean;
  sizeBytes?: number | null;
  minFreeMemoryBytes?: number;
}

export interface LocalChatStatus {
  selectedModel: string | null;
  activeModel: string | null;
  models: LocalModelOption[];
  installHint: string | null;
}

export interface LocalAcpStatus {
  agentId: string;
  selectedModel: string | null;
  activeModel: string | null;
  models: LocalModelOption[];
  installHint: string | null;
  adapterAvailable: boolean;
  sandboxReady: boolean;
  sandboxDetail: string;
  netguardCanStart: boolean;
  ready: boolean;
}

export type OllamaPullEvent =
  | {
      type: "progress";
      modelId: string;
      status: string;
      digest?: string | null;
      completed?: number | null;
      total?: number | null;
    }
  | { type: "finished"; modelId: string }
  | { type: "cancelled"; modelId: string }
  | { type: "error"; modelId: string; message: string };

export interface InlineCompletionStatus {
  settings: InlineCompletionSettings;
  activeModel: string | null;
  ollamaRunning: boolean;
  ollamaVersion?: string | null;
  endpoint?: string;
  models: LocalModelOption[];
  availableMemoryBytes: number;
  installHint: string | null;
  chat?: LocalChatStatus;
  localAcp?: LocalAcpStatus;
  activePulls?: string[];
}

export interface InlineCompletionHost {
  status(): Promise<InlineCompletionStatus>;
  save(settings: InlineCompletionSettings): Promise<void>;
  pullModel?(modelId: string, onEvent: (event: OllamaPullEvent) => void): Promise<void>;
  cancelPull?(modelId: string): Promise<void>;
  deleteModel?(modelId: string): Promise<void>;
  startNetguard?(): Promise<void>;
  openLocalAcp?(agentId: string): Promise<void>;
  onChanged?(listener: () => void): () => void;
}

const MIB = 1024 ** 2;
const GIB = 1024 ** 3;
const LLAMA_SERVER_ID = "llama.cpp/server";
const DEFAULT_ENDPOINT = "http://127.0.0.1:11434";

interface PullState {
  status: string;
  completed: number | null;
  total: number | null;
  cancelling: boolean;
}

function formatBytes(bytes: number): string {
  if (bytes >= GIB) return `${(bytes / GIB).toFixed(1)} GB`;
  return `${Math.max(1, Math.round(bytes / MIB))} MB`;
}

function formatPullSummary(state: PullState): string {
  if (state.cancelling) return "Cancelling download…";
  const label = state.status || "Downloading…";
  if (state.total && state.total > 0 && state.completed != null) {
    const pct = Math.min(100, Math.round((state.completed / state.total) * 100));
    return `${label} — ${pct}% (${formatBytes(state.completed)} / ${formatBytes(state.total)})`;
  }
  return label;
}

/**
 * Local AI runtime, completion (FIM) and local chat settings (`LOT-014` & Lot 1):
 * manages models on this machine through loopback Ollama. Nothing leaves the computer and no
 * account is needed.
 */
export class InlineCompletionPanel {
  readonly element: HTMLElement;
  private readonly content: HTMLElement;
  private readonly notice: HTMLElement;
  private pickers: { close(): void }[] = [];
  private disposed = false;
  private latestStatus: InlineCompletionStatus | null = null;
  private readonly activePulls = new Map<string, PullState>();
  private readonly deleting = new Set<string>();
  private startingNetguard = false;
  private readonly progressNodes = new Map<
    string,
    { text: HTMLElement; bar: HTMLProgressElement }
  >();
  private readonly stopChanged: (() => void) | undefined;

  constructor(
    private readonly doc: Document,
    private readonly host: InlineCompletionHost,
  ) {
    this.element = doc.createElement("section");
    this.element.className = "hilo-general hilo-inline-completion";
    this.element.setAttribute("aria-label", "Local AI");
    this.content = doc.createElement("div");
    this.notice = doc.createElement("p");
    this.notice.setAttribute("role", "status");
    this.element.append(this.content, this.notice);
    this.stopChanged = host.onChanged?.(() => {
      if (!this.disposed) void this.load();
    });
    void this.load();
  }

  destroy(): void {
    this.disposed = true;
    this.stopChanged?.();
    this.closePickers();
    this.progressNodes.clear();
    this.element.remove();
  }

  private closePickers(): void {
    for (const picker of this.pickers) picker.close();
    this.pickers = [];
  }

  private async load(): Promise<void> {
    try {
      const status = await this.host.status();
      if (this.disposed) return;
      this.latestStatus = status;
      for (const modelId of status.activePulls ?? []) {
        if (!this.activePulls.has(modelId)) {
          this.activePulls.set(modelId, {
            status: "Downloading…",
            completed: null,
            total: null,
            cancelling: false,
          });
        }
      }
      this.render(status);
    } catch (error) {
      if (!this.disposed) this.notice.textContent = String(error);
    }
  }

  private isPulling(modelId: string): boolean {
    return (
      this.activePulls.has(modelId) || (this.latestStatus?.activePulls?.includes(modelId) ?? false)
    );
  }

  private updateProgressDom(modelId: string, state: PullState): void {
    const nodes = this.progressNodes.get(modelId);
    if (!nodes) return;
    nodes.text.textContent = formatPullSummary(state);
    if (state.total && state.total > 0 && state.completed != null) {
      nodes.bar.max = state.total;
      nodes.bar.value = Math.min(state.completed, state.total);
    } else {
      nodes.bar.removeAttribute("value");
    }
  }

  private startPull(modelId: string): void {
    if (!this.host.pullModel || this.activePulls.has(modelId)) return;
    const state: PullState = {
      status: "Starting download…",
      completed: null,
      total: null,
      cancelling: false,
    };
    this.activePulls.set(modelId, state);
    this.notice.textContent = "";
    if (this.latestStatus) this.render(this.latestStatus);

    let terminalEvent: "finished" | "cancelled" | "error" | null = null;
    void this.host
      .pullModel(modelId, (event) => {
        if (this.disposed) return;
        if (event.type === "progress") {
          const current = this.activePulls.get(modelId) ?? state;
          current.status = event.status;
          current.completed = event.completed ?? null;
          current.total = event.total ?? null;
          this.activePulls.set(modelId, current);
          this.updateProgressDom(modelId, current);
        } else if (event.type === "finished") {
          terminalEvent = "finished";
          this.notice.textContent = "Model installed.";
        } else if (event.type === "cancelled") {
          terminalEvent = "cancelled";
          this.notice.textContent = "Download cancelled.";
        } else if (event.type === "error") {
          terminalEvent = "error";
          this.notice.textContent = event.message;
        }
      })
      .then(() => {
        if (!this.disposed && terminalEvent === null) {
          this.notice.textContent = "Model installed.";
        }
      })
      .catch((error: unknown) => {
        if (!this.disposed && terminalEvent !== "error") {
          this.notice.textContent = String(error);
        }
      })
      .finally(() => {
        this.activePulls.delete(modelId);
        if (!this.disposed) void this.load();
      });
  }

  private cancelPull(modelId: string): void {
    if (!this.host.cancelPull) return;
    const current = this.activePulls.get(modelId);
    if (current) {
      current.cancelling = true;
      this.updateProgressDom(modelId, current);
    }
    void this.host.cancelPull(modelId).catch((error: unknown) => {
      if (!this.disposed) this.notice.textContent = String(error);
    });
  }

  private deleteModel(modelId: string): void {
    if (!this.host.deleteModel || this.deleting.has(modelId) || this.isPulling(modelId)) return;
    this.deleting.add(modelId);
    this.notice.textContent = "Removing model…";
    if (this.latestStatus) this.render(this.latestStatus);

    void this.host
      .deleteModel(modelId)
      .then(() => {
        if (!this.disposed) this.notice.textContent = "Model removed.";
      })
      .catch((error: unknown) => {
        if (!this.disposed) this.notice.textContent = String(error);
      })
      .finally(() => {
        this.deleting.delete(modelId);
        if (!this.disposed) void this.load();
      });
  }

  private startNetguard(): void {
    if (!this.host.startNetguard || this.startingNetguard) return;
    this.startingNetguard = true;
    this.notice.textContent = "Starting hilo-netguard (administrator permission required)…";
    if (this.latestStatus) this.render(this.latestStatus);

    void this.host
      .startNetguard()
      .then(() => {
        if (!this.disposed) {
          this.notice.textContent = "Windows sandbox network service (hilo-netguard) is running.";
        }
      })
      .catch((error: unknown) => {
        if (!this.disposed) {
          this.notice.textContent = error instanceof Error ? error.message : String(error);
        }
      })
      .finally(() => {
        this.startingNetguard = false;
        if (!this.disposed) void this.load();
      });
  }

  private openLocalAcp(agentId: string): void {
    if (!this.host.openLocalAcp) return;
    this.notice.textContent = "";
    void this.host.openLocalAcp(agentId).catch((error: unknown) => {
      if (!this.disposed) {
        this.notice.textContent = error instanceof Error ? error.message : String(error);
      }
    });
  }

  private buildModelPicker(
    labelId: string,
    models: readonly LocalModelOption[],
    selectedId: string | null,
    activeId: string | null,
    onChoose: (modelId: string | null) => void,
  ): Picker<string> {
    const recommended = models.find((m) => m.id === activeId);
    const automatic = selectedId
      ? "Automatic"
      : recommended
        ? `Automatic (${recommended.name})`
        : "Automatic (no local model fits in memory)";
    const choices = new Map<string, string | null>([[automatic, null]]);
    for (const entry of models) {
      const notes = [
        entry.id === LLAMA_SERVER_ID
          ? "externally managed"
          : entry.installed
            ? entry.sizeBytes
              ? formatBytes(entry.sizeBytes)
              : ""
            : "not installed",
        entry.fitsInMemory ? "" : "needs more free memory",
      ].filter(Boolean);
      choices.set(notes.length ? `${entry.name} — ${notes.join(", ")}` : entry.name, entry.id);
    }
    const current = [...choices].find(([, id]) => id === selectedId)?.[0] ?? automatic;
    const picker = new Picker<string>(this.doc, {
      label: "Model",
      labelId,
      values: [...choices.keys()],
      current,
      checkAtEnd: true,
      onChoose: (label) => onChoose(choices.get(label) ?? null),
    });
    this.pickers.push(picker);
    return picker;
  }

  private buildModelStatusRow(options: {
    rowId: string;
    ollamaRunning: boolean;
    target: LocalModelOption | undefined;
    activeId: string | null;
    installHint: string | null;
  }): HTMLElement {
    const doc = this.doc;
    const { rowId, ollamaRunning, target, activeId, installHint } = options;
    const targetId = target?.id ?? activeId;
    const pulling = targetId ? this.isPulling(targetId) : false;
    const deleting = targetId ? this.deleting.has(targetId) : false;

    const actions = doc.createElement("div");
    actions.className = "hilo-ollama-actions";

    let summary: string;
    let progressBar: HTMLProgressElement | null = null;
    let showCommand = false;

    if (targetId === LLAMA_SERVER_ID) {
      summary =
        "Start llama-server on 127.0.0.1:8080 with a single model. Inline suggestions require FIM support.";
    } else if (!ollamaRunning) {
      summary = "Ollama is not running.";
    } else if (pulling && targetId) {
      const pullState = this.activePulls.get(targetId) ?? {
        status: "Downloading…",
        completed: null,
        total: null,
        cancelling: false,
      };
      summary = formatPullSummary(pullState);
      progressBar = doc.createElement("progress");
      progressBar.className = "hilo-ollama-progress";
      if (pullState.total && pullState.total > 0 && pullState.completed != null) {
        progressBar.max = pullState.total;
        progressBar.value = Math.min(pullState.completed, pullState.total);
      }
      if (this.host.cancelPull) {
        const cancelBtn = doc.createElement("button");
        cancelBtn.type = "button";
        cancelBtn.className = "hilo-general-trigger is-plain";
        cancelBtn.textContent = "Cancel";
        cancelBtn.disabled = pullState.cancelling;
        cancelBtn.dataset.action = "cancel-pull";
        cancelBtn.dataset.modelId = targetId;
        cancelBtn.addEventListener("click", () => this.cancelPull(targetId));
        actions.append(cancelBtn);
      }
    } else if (installHint || (target && !target.installed)) {
      summary = installHint
        ? "The model is not installed yet. Run:"
        : "The model is not installed yet.";
      showCommand = Boolean(installHint);
      if (this.host.pullModel && targetId) {
        const installBtn = doc.createElement("button");
        installBtn.type = "button";
        installBtn.className = "hilo-general-trigger is-plain";
        installBtn.textContent = "Install";
        installBtn.dataset.action = "install-model";
        installBtn.dataset.modelId = targetId;
        installBtn.addEventListener("click", () => this.startPull(targetId));
        actions.append(installBtn);
      }
    } else if (targetId) {
      const sizeNote = target?.sizeBytes ? ` (${formatBytes(target.sizeBytes)})` : "";
      summary = `Ready: ${target?.name ?? targetId}.${sizeNote}`;
      if (this.host.deleteModel) {
        const removeBtn = doc.createElement("button");
        removeBtn.type = "button";
        removeBtn.className = "hilo-general-trigger is-plain is-danger";
        removeBtn.textContent = deleting ? "Removing…" : "Remove";
        removeBtn.disabled = deleting;
        removeBtn.dataset.action = "delete-model";
        removeBtn.dataset.modelId = targetId;
        removeBtn.addEventListener("click", () => this.deleteModel(targetId));
        actions.append(removeBtn);
      }
    } else {
      summary = "No local model fits in memory.";
    }

    const statusRow = row(
      doc,
      rowId,
      "Status",
      summary,
      actions.childElementCount > 0 ? actions : undefined,
    );
    const textCol = statusRow.firstElementChild;
    const summaryParagraph = textCol?.querySelector("p") ?? null;
    if (progressBar && targetId && summaryParagraph) {
      textCol?.append(progressBar);
      this.progressNodes.set(targetId, { text: summaryParagraph, bar: progressBar });
    }
    if (showCommand && installHint) {
      const code = doc.createElement("code");
      code.textContent = installHint;
      textCol?.append(code);
    }
    return statusRow;
  }

  private render(status: InlineCompletionStatus): void {
    const doc = this.doc;
    this.closePickers();
    this.progressNodes.clear();

    let settings = status.settings;
    const save = (change: Partial<InlineCompletionSettings>) => {
      settings = { ...settings, ...change };
      this.notice.textContent = "Saving…";
      this.host
        .save(settings)
        .then(() => this.load())
        .then(() => {
          if (!this.disposed) this.notice.textContent = "Saved.";
        })
        .catch((error: unknown) => {
          if (!this.disposed) this.notice.textContent = String(error);
        });
    };

    // 1. Ollama Runtime
    const runtimeHeading = doc.createElement("h3");
    runtimeHeading.textContent = "Ollama Runtime";
    const refresh = doc.createElement("button");
    refresh.type = "button";
    refresh.className = "hilo-general-trigger is-plain";
    refresh.textContent = "Check again";
    refresh.addEventListener("click", () => {
      this.notice.textContent = "";
      void this.load();
    });
    const endpoint = status.endpoint ?? DEFAULT_ENDPOINT;
    const memory = `${(status.availableMemoryBytes / GIB).toFixed(1)} GB of memory free.`;
    const versionNote = status.ollamaVersion ? ` (v${status.ollamaVersion})` : "";
    const runtimeState = status.ollamaRunning
      ? `Running at ${endpoint}${versionNote}.`
      : `Ollama is not running (${endpoint}). Install it from ollama.com and start it.`;
    const runtimeCard = card(
      doc,
      row(doc, "ollama-runtime", "Runtime", `${runtimeState} ${memory}`, refresh),
    );

    // 2. AI Completion (FIM)
    const completionHeading = doc.createElement("h3");
    completionHeading.textContent = "AI Completion (FIM)";
    const completionPicker = this.buildModelPicker(
      "hilo-general-completion-model-label",
      status.models,
      status.settings.modelId,
      status.activeModel,
      (modelId) => save({ modelId }),
    );
    const completionTarget = status.models.find((m) => m.id === status.activeModel);
    const completionStatusRow = this.buildModelStatusRow({
      rowId: "completion-status",
      ollamaRunning: status.ollamaRunning,
      target: completionTarget,
      activeId: status.activeModel,
      installHint: status.installHint,
    });
    const completionCard = card(
      doc,
      row(
        doc,
        "completion",
        "Show suggestions while typing",
        "Suggests the rest of the line with a model on this computer through Ollama or llama.cpp. Your code never leaves the machine and no account is needed. Tab accepts, Escape dismisses.",
        toggle(doc, status.settings.enabled, "hilo-general-completion-label", (enabled) =>
          save({ enabled }),
        ),
      ),
      row(
        doc,
        "completion-model",
        "Model",
        "The local fill-in-the-middle model that writes suggestions",
        completionPicker.element,
      ),
      completionStatusRow,
    );

    const blocks: HTMLElement[] = [runtimeHeading, runtimeCard, completionHeading, completionCard];

    // 3. Local Chat
    if (status.chat) {
      const chat = status.chat;
      const chatHeading = doc.createElement("h3");
      chatHeading.textContent = "Local Chat";
      const chatPicker = this.buildModelPicker(
        "hilo-general-chat-model-label",
        chat.models,
        chat.selectedModel,
        chat.activeModel,
        (chatModelId) => save({ chatModelId }),
      );
      const chatTarget = chat.models.find((m) => m.id === chat.activeModel);
      const chatStatusRow = this.buildModelStatusRow({
        rowId: "chat-status",
        ollamaRunning: status.ollamaRunning,
        target: chatTarget,
        activeId: chat.activeModel,
        installHint: chat.installHint,
      });
      const chatCard = card(
        doc,
        row(
          doc,
          "chat-model",
          "Model",
          "The local chat/instruct model used by the Local chat panel",
          chatPicker.element,
        ),
        chatStatusRow,
      );
      blocks.push(chatHeading, chatCard);
    }

    // 4. Local ACP Agent (Ollama, fully isolated sandbox + L7 AgentGateway)
    if (status.localAcp) {
      const acp = status.localAcp;
      const acpHeading = doc.createElement("h3");
      acpHeading.textContent = "Local ACP Agent (Ollama)";
      const acpPicker = this.buildModelPicker(
        "hilo-general-acp-model-label",
        acp.models,
        acp.selectedModel,
        acp.activeModel,
        (acpModelId) => save({ acpModelId }),
      );
      const acpTarget = acp.models.find((m) => m.id === acp.activeModel);
      const acpModelStatusRow = this.buildModelStatusRow({
        rowId: "local-acp-model-status",
        ollamaRunning: status.ollamaRunning,
        target: acpTarget,
        activeId: acp.activeModel,
        installHint: acp.installHint,
      });

      const checks = [
        `Ollama: ${status.ollamaRunning ? "running" : "stopped"}`,
        `Tool-calling model: ${acpTarget?.installed ? "installed" : "not installed"}`,
        `Adapter: ${acp.adapterAvailable ? "ready" : "missing (hilo-local-acp)"}`,
        `Sandbox: ${acp.sandboxDetail}`,
      ].join(" · ");
      const readinessSummary = acp.ready
        ? `Ready for isolated Local ACP sessions. ${checks}`
        : `Not ready yet. ${checks}`;

      const acpActions = doc.createElement("div");
      acpActions.className = "hilo-ollama-actions";
      if (acp.netguardCanStart && this.host.startNetguard) {
        const startBtn = doc.createElement("button");
        startBtn.type = "button";
        startBtn.className = "hilo-general-trigger is-plain";
        startBtn.textContent = this.startingNetguard ? "Starting…" : "Start hilo-netguard";
        startBtn.disabled = this.startingNetguard;
        startBtn.dataset.action = "start-netguard";
        startBtn.addEventListener("click", () => this.startNetguard());
        acpActions.append(startBtn);
      }
      if (acp.ready && this.host.openLocalAcp) {
        const openBtn = doc.createElement("button");
        openBtn.type = "button";
        openBtn.className = "hilo-general-trigger is-plain";
        openBtn.textContent = "Open Local ACP";
        openBtn.dataset.action = "open-local-acp";
        openBtn.addEventListener("click", () => this.openLocalAcp(acp.agentId));
        acpActions.append(openBtn);
      }

      const acpReadinessRow = row(
        doc,
        "local-acp-readiness",
        "Isolation & Readiness",
        readinessSummary,
        acpActions.childElementCount > 0 ? acpActions : undefined,
      );

      const acpCard = card(
        doc,
        row(
          doc,
          "local-acp-model",
          "Tool-calling model",
          "Local model used by the sandboxed Local ACP agent via AgentGateway and Hilo MCP",
          acpPicker.element,
        ),
        acpModelStatusRow,
        acpReadinessRow,
      );
      blocks.push(acpHeading, acpCard);
    }

    this.content.replaceChildren(...blocks);
  }
}
