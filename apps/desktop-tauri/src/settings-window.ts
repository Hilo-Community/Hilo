import {
  type InlineCompletionStatus,
  type OllamaPullEvent,
  SETTINGS_SECTIONS,
  SettingsPage,
  type SettingsSectionId,
  UiPreferences,
  browserStorage,
  watchTheme,
} from "@hilo/web-ui";
import { Channel, invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { createTauriAgentRegistryHost } from "./tauri-agent-registry-host.js";

function parseSettingsSection(value: string | null | undefined): SettingsSectionId | null {
  if (!value) return null;
  return SETTINGS_SECTIONS.find((section) => section.id === value)?.id ?? null;
}

/** Entry point for the independent native Settings window; never boots another editor. */
export function mountSettingsWindow(root: HTMLElement): void {
  root.className = "hilo-standalone-settings";
  const preferences = new UiPreferences(browserStorage(document));
  const stopThemeWatch = watchTheme(document, preferences);
  const page = new SettingsPage(document, {
    agentRegistry: createTauriAgentRegistryHost(invoke),
    inlineCompletion: {
      status: () => invoke<InlineCompletionStatus>("inline_completion_status_command"),
      save: (settings) => invoke("set_inline_completion_settings_command", { settings }),
      pullModel: (modelId, onEvent) => {
        const channel = new Channel<OllamaPullEvent>();
        channel.onmessage = onEvent;
        return invoke("ollama_pull_model_command", { modelId, onEvent: channel });
      },
      cancelPull: (modelId) => invoke("ollama_cancel_pull_command", { modelId }),
      deleteModel: (modelId) => invoke("ollama_delete_model_command", { modelId }),
      startNetguard: () => invoke("agent_netguard_start_command"),
      openLocalAcp: (agentId) => invoke("agent_registry_open_command", { agentId }),
      onChanged: (listener) => {
        let stopChanged: (() => void) | undefined;
        let stopped = false;
        void listen("local-ai-changed", () => {
          if (!stopped) listener();
        }).then((unlisten) => {
          if (stopped) unlisten();
          else stopChanged = unlisten;
        });
        return () => {
          stopped = true;
          stopChanged?.();
        };
      },
    },
    preferences,
  });
  root.replaceChildren(page.element);
  if (navigator.userAgent.includes("Macintosh")) {
    // The native header is hidden (commands/window.rs): keep the top strip clear and draggable.
    root.classList.add("is-overlay-titlebar");
    const drag = document.createElement("div");
    drag.className = "hilo-settings-drag";
    drag.setAttribute("data-tauri-drag-region", "");
    root.append(drag);
  }
  const initialSection = parseSettingsSection(
    new URLSearchParams(window.location.search).get("section"),
  );
  if (initialSection) page.showSection(initialSection);
  else page.showGeneral();
  let stop: (() => void) | undefined;
  let disposed = false;
  void listen<string | null>("settings-reopened", (event) => {
    const requested = parseSettingsSection(event.payload);
    if (requested) page.showSection(requested);
    else page.showGeneral();
  }).then((unlisten) => {
    if (disposed) unlisten();
    else stop = unlisten;
  });
  window.addEventListener(
    "pagehide",
    () => {
      disposed = true;
      stop?.();
      stopThemeWatch();
      page.destroy();
    },
    { once: true },
  );
}
