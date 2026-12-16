// @vitest-environment happy-dom
import { describe, expect, it, vi } from "vitest";
import {
  type InlineCompletionHost,
  InlineCompletionPanel,
  type InlineCompletionSettings,
  type InlineCompletionStatus,
  type OllamaPullEvent,
} from "../../src/settings/panels/inline-completion-panel.js";

const settle = () => new Promise((resolve) => setTimeout(resolve, 0));

function status(overrides: Partial<InlineCompletionStatus> = {}): InlineCompletionStatus {
  return {
    settings: { enabled: true, modelId: null },
    activeModel: "ollama/qwen2.5-coder:1.5b-base",
    ollamaRunning: true,
    models: [
      {
        id: "ollama/qwen2.5-coder:1.5b-base",
        name: "Qwen 1.5B",
        installed: true,
        fitsInMemory: true,
      },
      {
        id: "ollama/qwen2.5-coder:7b-base",
        name: "Qwen 7B",
        installed: false,
        fitsInMemory: false,
      },
    ],
    availableMemoryBytes: 4 * 1024 ** 3,
    installHint: null,
    ...overrides,
  };
}

function mount(initial: InlineCompletionStatus, hostOverrides: Partial<InlineCompletionHost> = {}) {
  const saved: InlineCompletionSettings[] = [];
  let current = initial;
  const panel = new InlineCompletionPanel(document, {
    status: async () => current,
    save: async (settings) => {
      saved.push(settings);
      current = {
        ...current,
        settings,
        ...(current.chat
          ? {
              chat: {
                ...current.chat,
                selectedModel: settings.chatModelId ?? null,
              },
            }
          : {}),
      };
    },
    ...hostOverrides,
  });
  document.body.append(panel.element);
  return {
    panel,
    saved,
    setStatus: (next: InlineCompletionStatus) => {
      current = next;
    },
  };
}

describe("LOT-014 — local AI completion settings", () => {
  it("says what is ready and saves the user's choice", async () => {
    const { panel, saved } = mount(status());
    await settle();
    expect(panel.element.textContent).toContain("Ready: Qwen 1.5B.");
    expect(panel.element.textContent).toContain("Automatic (Qwen 1.5B)");
    expect(panel.element.textContent).toContain("Qwen 7B — not installed, needs more free memory");
    [...panel.element.querySelectorAll<HTMLButtonElement>('[role="menuitemradio"]')]
      .find((item) => item.textContent?.startsWith("Qwen 7B"))
      ?.click();
    await settle();
    panel.element.querySelector<HTMLButtonElement>('[role="switch"]')?.click();
    await settle();
    expect(saved).toEqual([
      { enabled: true, modelId: "ollama/qwen2.5-coder:7b-base" },
      { enabled: false, modelId: "ollama/qwen2.5-coder:7b-base" },
    ]);
    panel.destroy();
  });

  it("tells how to get the runtime or the model when they are missing", async () => {
    const stopped = mount(status({ ollamaRunning: false }));
    await settle();
    expect(stopped.panel.element.textContent).toContain("Ollama is not running");
    stopped.panel.destroy();
    const missing = mount(status({ installHint: "ollama pull qwen2.5-coder:1.5b-base" }));
    await settle();
    expect(missing.panel.element.querySelector("code")?.textContent).toBe(
      "ollama pull qwen2.5-coder:1.5b-base",
    );
    missing.panel.destroy();
  });

  it("shows independent completion and local chat statuses and saves chat model choice", async () => {
    const { panel, saved } = mount(
      status({
        settings: { enabled: true, modelId: null, chatModelId: null },
        ollamaVersion: "0.6.5",
        endpoint: "http://127.0.0.1:11434",
        chat: {
          selectedModel: null,
          activeModel: "ollama/qwen2.5-coder:1.5b",
          models: [
            {
              id: "ollama/qwen2.5-coder:1.5b",
              name: "Qwen2.5-Coder 1.5B (local chat)",
              installed: false,
              fitsInMemory: true,
            },
            {
              id: "ollama/qwen2.5-coder:7b",
              name: "Qwen2.5-Coder 7B (local chat)",
              installed: false,
              fitsInMemory: false,
            },
          ],
          installHint: "ollama pull qwen2.5-coder:1.5b",
        },
      }),
    );
    await settle();
    expect(panel.element.textContent).toContain("Running at http://127.0.0.1:11434 (v0.6.5).");
    expect(panel.element.textContent).toContain("Ready: Qwen 1.5B.");
    expect(panel.element.textContent).toContain("Local Chat");
    expect(panel.element.querySelector("code")?.textContent).toBe("ollama pull qwen2.5-coder:1.5b");

    [...panel.element.querySelectorAll<HTMLButtonElement>('[role="menuitemradio"]')]
      .find((item) => item.textContent?.startsWith("Qwen2.5-Coder 7B (local chat)"))
      ?.click();
    await settle();
    expect(saved).toEqual([
      { enabled: true, modelId: null, chatModelId: "ollama/qwen2.5-coder:7b" },
    ]);
    panel.destroy();
  });

  it("installs a missing model with progress, supports cancel, and removes installed models", async () => {
    let emitEvent: ((event: OllamaPullEvent) => void) | undefined;
    let resolvePull: (() => void) | undefined;
    const pullModel = vi.fn(
      (_modelId: string, onEvent: (event: OllamaPullEvent) => void) =>
        new Promise<void>((resolve) => {
          emitEvent = onEvent;
          resolvePull = resolve;
        }),
    );
    const cancelPull = vi.fn(async (modelId: string) => {
      emitEvent?.({ type: "cancelled", modelId });
      resolvePull?.();
    });
    const deleteModel = vi.fn(async () => undefined);

    const chatMissing = status({
      settings: { enabled: true, modelId: null, chatModelId: null },
      chat: {
        selectedModel: null,
        activeModel: "ollama/qwen2.5-coder:1.5b",
        models: [
          {
            id: "ollama/qwen2.5-coder:1.5b",
            name: "Qwen2.5-Coder 1.5B (local chat)",
            installed: false,
            fitsInMemory: true,
          },
        ],
        installHint: "ollama pull qwen2.5-coder:1.5b",
      },
    });

    const { panel, setStatus } = mount(chatMissing, {
      pullModel,
      cancelPull,
      deleteModel,
    });
    await settle();

    // Start install of the missing Local Chat model
    const installBtn = panel.element.querySelector<HTMLButtonElement>(
      'button[data-action="install-model"][data-model-id="ollama/qwen2.5-coder:1.5b"]',
    );
    expect(installBtn?.textContent).toBe("Install");
    installBtn?.click();
    expect(pullModel).toHaveBeenCalledOnce();
    expect(pullModel.mock.calls[0]?.[0]).toBe("ollama/qwen2.5-coder:1.5b");

    // Stream live progress without losing the Cancel button
    emitEvent?.({
      type: "progress",
      modelId: "ollama/qwen2.5-coder:1.5b",
      status: "downloading",
      completed: 500 * 1024 ** 2,
      total: 1000 * 1024 ** 2,
    });
    expect(panel.element.textContent).toContain("downloading — 50%");
    const progressEl = panel.element.querySelector<HTMLProgressElement>("progress");
    expect(progressEl?.value).toBe(500 * 1024 ** 2);

    // Cancel the in-flight pull and verify refresh
    const cancelBtn = panel.element.querySelector<HTMLButtonElement>(
      'button[data-action="cancel-pull"][data-model-id="ollama/qwen2.5-coder:1.5b"]',
    );
    expect(cancelBtn?.textContent).toBe("Cancel");
    cancelBtn?.click();
    await settle();
    expect(cancelPull).toHaveBeenCalledWith("ollama/qwen2.5-coder:1.5b");
    expect(panel.element.textContent).toContain("Download cancelled.");

    // Remove the installed completion model and refresh status
    setStatus(
      status({
        settings: { enabled: true, modelId: null, chatModelId: null },
        models: [
          {
            id: "ollama/qwen2.5-coder:1.5b-base",
            name: "Qwen 1.5B",
            installed: false,
            fitsInMemory: true,
          },
        ],
        installHint: "ollama pull qwen2.5-coder:1.5b-base",
      }),
    );
    const removeBtn = panel.element.querySelector<HTMLButtonElement>(
      'button[data-action="delete-model"][data-model-id="ollama/qwen2.5-coder:1.5b-base"]',
    );
    expect(removeBtn?.textContent).toBe("Remove");
    removeBtn?.click();
    await settle();
    expect(deleteModel).toHaveBeenCalledWith("ollama/qwen2.5-coder:1.5b-base");
    expect(panel.element.textContent).toContain("Model removed.");
    expect(panel.element.querySelector("code")?.textContent).toBe(
      "ollama pull qwen2.5-coder:1.5b-base",
    );
    panel.destroy();
  });

  it("shows aggregated Local ACP readiness, hilo-netguard start action, model selection, and launch button", async () => {
    const startNetguard = vi.fn(async () => undefined);
    const openLocalAcp = vi.fn(async () => undefined);
    const { panel, saved, setStatus } = mount(
      status({
        settings: { enabled: true, modelId: null, chatModelId: null, acpModelId: null },
        localAcp: {
          agentId: "local-ollama-acp",
          selectedModel: null,
          activeModel: "ollama/qwen2.5-coder:7b",
          models: [
            {
              id: "ollama/qwen2.5-coder:7b",
              name: "Qwen2.5-Coder 7B (local ACP)",
              installed: true,
              fitsInMemory: true,
            },
            {
              id: "ollama/qwen3:8b",
              name: "Qwen3 8B (local ACP)",
              installed: false,
              fitsInMemory: true,
            },
          ],
          installHint: null,
          adapterAvailable: true,
          sandboxReady: false,
          sandboxDetail:
            "Windows sandbox network service (hilo-netguard) is not running: required for Local ACP loopback proxy isolation.",
          netguardCanStart: true,
          ready: false,
        },
      }),
      { startNetguard, openLocalAcp },
    );
    await settle();

    expect(panel.element.textContent).toContain("Local ACP Agent (Ollama)");
    expect(panel.element.textContent).toContain("Not ready yet.");
    expect(panel.element.textContent).toContain("hilo-netguard");
    expect(panel.element.querySelector('button[data-action="open-local-acp"]')).toBeNull();

    // Selecting Qwen3 8B saves acpModelId cleanly
    [...panel.element.querySelectorAll<HTMLButtonElement>('[role="menuitemradio"]')]
      .find((item) => item.textContent?.startsWith("Qwen3 8B (local ACP)"))
      ?.click();
    await settle();
    expect(saved).toEqual([
      {
        enabled: true,
        modelId: null,
        chatModelId: null,
        acpModelId: "ollama/qwen3:8b",
      },
    ]);

    // Starting hilo-netguard updates status to ready and reveals Open Local ACP
    setStatus(
      status({
        settings: {
          enabled: true,
          modelId: null,
          chatModelId: null,
          acpModelId: "ollama/qwen3:8b",
        },
        localAcp: {
          agentId: "local-ollama-acp",
          selectedModel: "ollama/qwen3:8b",
          activeModel: "ollama/qwen3:8b",
          models: [
            {
              id: "ollama/qwen2.5-coder:7b",
              name: "Qwen2.5-Coder 7B (local ACP)",
              installed: true,
              fitsInMemory: true,
            },
            {
              id: "ollama/qwen3:8b",
              name: "Qwen3 8B (local ACP)",
              installed: true,
              fitsInMemory: true,
            },
          ],
          installHint: null,
          adapterAvailable: true,
          sandboxReady: true,
          sandboxDetail: "Windows AppContainer + hilo-netguard loopback proxy isolation is ready.",
          netguardCanStart: false,
          ready: true,
        },
      }),
    );

    const startBtn = panel.element.querySelector<HTMLButtonElement>(
      'button[data-action="start-netguard"]',
    );
    expect(startBtn?.textContent).toBe("Start hilo-netguard");
    startBtn?.click();
    await settle();
    expect(startNetguard).toHaveBeenCalledOnce();
    expect(panel.element.textContent).toContain("Ready for isolated Local ACP sessions.");

    const openBtn = panel.element.querySelector<HTMLButtonElement>(
      'button[data-action="open-local-acp"]',
    );
    expect(openBtn?.textContent).toBe("Open Local ACP");
    openBtn?.click();
    await settle();
    expect(openLocalAcp).toHaveBeenCalledWith("local-ollama-acp");
    panel.destroy();
  });
});

it("keeps llama-server independent from Ollama install and removal", async () => {
  const id = "llama.cpp/server";
  const { panel } = mount(
    status({
      settings: { enabled: true, modelId: id },
      activeModel: id,
      ollamaRunning: false,
      models: [{ id, name: "llama.cpp", installed: false, fitsInMemory: true }],
    }),
  );
  await settle();
  expect(panel.element.textContent).toContain("Start llama-server");
  expect(panel.element.querySelector('[data-action="install-model"]')).toBeNull();
  panel.destroy();
});
