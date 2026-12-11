import { Picker, card, row, toggle } from "./controls.js";
import { PanelNotices } from "./notice.js";

export interface InlineCompletionSettings {
  enabled: boolean;
  /** `null`: the largest local model that fits in memory. */
  modelId: string | null;
}
export interface InlineCompletionStatus {
  settings: InlineCompletionSettings;
  activeModel: string | null;
  ollamaRunning: boolean;
  models: { id: string; name: string; installed: boolean; fitsInMemory: boolean }[];
  availableMemoryBytes: number;
  installHint: string | null;
}
export interface InlineCompletionHost {
  status(): Promise<InlineCompletionStatus>;
  save(settings: InlineCompletionSettings): Promise<void>;
}

const GIB = 1024 ** 3;

/**
 * Local AI completion (`LOT-014`): a model on this machine through Ollama. Nothing leaves the
 * computer and no account is needed; this panel only says what is ready and what is missing.
 */
export class InlineCompletionPanel {
  readonly element: HTMLElement;
  private readonly content: HTMLElement;
  private readonly notice: HTMLElement;
  private readonly notices = new PanelNotices();
  private picker: { close(): void } | undefined;
  private disposed = false;

  constructor(
    private readonly doc: Document,
    private readonly host: InlineCompletionHost,
  ) {
    this.element = doc.createElement("section");
    this.element.className = "hilo-general hilo-inline-completion";
    this.element.setAttribute("aria-label", "Local AI completion");
    this.content = doc.createElement("div");
    this.notice = doc.createElement("p");
    this.notice.setAttribute("role", "status");
    this.element.append(this.content, this.notice);
    void this.load();
  }

  destroy(): void {
    this.disposed = true;
    this.notices.clear();
    this.picker?.close();
    this.element.remove();
  }

  private async load(): Promise<void> {
    try {
      const status = await this.host.status();
      if (!this.disposed) this.render(status);
    } catch (error) {
      if (!this.disposed) this.notices.show(this.notice, String(error));
    }
  }

  private render(status: InlineCompletionStatus): void {
    const doc = this.doc;
    const heading = doc.createElement("h3");
    heading.textContent = "AI Completion";

    let settings = status.settings;
    const save = (change: Partial<InlineCompletionSettings>) => {
      settings = { ...settings, ...change };
      this.notices.show(this.notice, "");
      this.element.setAttribute("aria-busy", "true");
      this.host
        .save(settings)
        .then(() => this.load())
        .catch((error: unknown) => {
          if (!this.disposed) this.notices.show(this.notice, String(error));
        })
        .finally(() => this.element.removeAttribute("aria-busy"));
    };

    const recommended = status.models.find((m) => m.id === status.activeModel);
    const automatic = recommended
      ? `Automatic (${recommended.name})`
      : "Automatic (no local model fits in memory)";
    const choices = new Map<string, string | null>([[automatic, null]]);
    for (const entry of status.models) {
      const notes = [
        entry.installed ? "" : "not installed",
        entry.fitsInMemory ? "" : "needs more free memory",
      ].filter(Boolean);
      choices.set(notes.length ? `${entry.name} — ${notes.join(", ")}` : entry.name, entry.id);
    }
    const current = [...choices].find(([, id]) => id === status.settings.modelId)?.[0] ?? automatic;
    this.picker?.close();
    const model = new Picker<string>(doc, {
      label: "Model",
      labelId: "hilo-general-completion-model-label",
      values: [...choices.keys()],
      current,
      checkAtEnd: true,
      onChoose: (label) => save({ modelId: choices.get(label) ?? null }),
    });
    this.picker = model;

    const refresh = doc.createElement("button");
    refresh.type = "button";
    refresh.className = "hilo-general-trigger is-plain";
    refresh.textContent = "Check again";
    refresh.addEventListener("click", () => {
      this.notices.show(this.notice, "");
      void this.load();
    });

    const memory = `${(status.availableMemoryBytes / GIB).toFixed(1)} GB of memory free.`;
    const state = !status.ollamaRunning
      ? "Ollama is not running. Install it from ollama.com and start it."
      : status.installHint
        ? "The model is not installed yet. Run:"
        : status.activeModel
          ? `Ready: ${recommended?.name ?? status.activeModel}.`
          : "";
    const statusRow = row(
      doc,
      "completion-status",
      "Status",
      [state, memory].filter(Boolean).join(" "),
      refresh,
    );
    if (status.ollamaRunning && status.installHint) {
      const code = doc.createElement("code");
      code.textContent = status.installHint;
      statusRow.firstElementChild?.append(code);
    }

    this.content.replaceChildren(
      heading,
      card(
        doc,
        row(
          doc,
          "completion",
          "Show suggestions while typing",
          "Suggests the rest of the line with a model on this computer through Ollama. Your code never leaves the machine and no account is needed. Tab accepts, Escape dismisses.",
          toggle(doc, status.settings.enabled, "hilo-general-completion-label", (enabled) =>
            save({ enabled }),
          ),
        ),
        row(
          doc,
          "completion-model",
          "Model",
          "The local model that writes suggestions",
          model.element,
        ),
        statusRow,
      ),
    );
  }
}
