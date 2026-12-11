import {
  type InlineCompletionStatus,
  SettingsPage,
  UiPreferences,
  browserStorage,
  watchTheme,
} from "@hilo/web-ui";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { cloudHost } from "./cloud-host.js";
import { createTauriAgentRegistryHost } from "./tauri-agent-registry-host.js";

/** Entry point for the independent native Settings window; never boots another editor. */
export function mountSettingsWindow(root: HTMLElement): void {
  root.className = "hilo-standalone-settings";
  const preferences = new UiPreferences(browserStorage(document));
  const stopThemeWatch = watchTheme(document, preferences);
  const createPage = () =>
    new SettingsPage(document, {
      cloudHost,
      agentRegistry: createTauriAgentRegistryHost(invoke),
      inlineCompletion: {
        status: () => invoke<InlineCompletionStatus>("inline_completion_status_command"),
        save: (settings) => invoke("set_inline_completion_settings_command", { settings }),
      },
      preferences,
    });
  let page = createPage();
  root.replaceChildren(page.element);
  if (navigator.userAgent.includes("Macintosh")) {
    // The native header is hidden (commands/window.rs): keep the top strip clear and draggable.
    root.classList.add("is-overlay-titlebar");
    const drag = document.createElement("div");
    drag.className = "hilo-settings-drag";
    drag.setAttribute("data-tauri-drag-region", "");
    root.append(drag);
  }
  page.showGeneral();
  let hidden = true;
  let disposed = false;
  // Discard transient forms and prepare General while the native window is hidden.
  const reset = () => {
    page.destroy();
    page = createPage();
    root.prepend(page.element);
    page.showGeneral();
  };
  const onStorage = (event: StorageEvent) => {
    if (hidden && (event.key === null || event.key.startsWith("hilo.settings."))) reset();
  };
  window.addEventListener("storage", onStorage);
  const listeners = [
    listen<string>("settings-reopened", ({ payload }) => {
      if (payload === "cloud") page.showCloud();
      else if (!hidden) page.showGeneral();
      hidden = false;
    }),
    listen("settings-hidden", () => {
      hidden = true;
      reset();
    }),
  ];
  void Promise.all(listeners).then(() => {
    if (!disposed) return invoke<void>("settings_ready_command");
  });
  window.addEventListener(
    "pagehide",
    () => {
      disposed = true;
      window.removeEventListener("storage", onStorage);
      for (const listener of listeners) void listener.then((stop) => stop());
      stopThemeWatch();
      page.destroy();
    },
    { once: true },
  );
}
