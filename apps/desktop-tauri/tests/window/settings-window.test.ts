// @vitest-environment happy-dom
import { expect, it, vi } from "vitest";
import { mountSettingsWindow } from "../../src/window/settings-window.js";

const { events, invoke } = vi.hoisted(() => ({
  events: new Map<string, (event: { payload?: string }) => void>(),
  invoke: vi.fn(),
}));

vi.mock("@tauri-apps/api/core", () => ({ invoke }));
vi.mock("@tauri-apps/api/event", () => ({
  listen: async (name: string, handler: (event: { payload?: string }) => void) => {
    events.set(name, handler);
    return () => events.delete(name);
  },
}));

it("opens the pre-rendered General panel and resets search while hidden", async () => {
  const root = document.createElement("div");
  document.body.append(root);
  try {
    mountSettingsWindow(root);
    await vi.waitFor(() => expect(invoke).toHaveBeenCalledWith("settings_ready_command"));
    const initial = root.querySelector(".hilo-settings-category");
    expect(initial).toBeTruthy();
    events.get("settings-reopened")?.({ payload: "general" });
    expect(root.querySelector(".hilo-settings-category")).toBe(initial);
    const search = root.querySelector<HTMLInputElement>(".hilo-settings-search input");
    if (!search) throw new Error("Missing settings search");
    search.value = "no matching setting";
    search.dispatchEvent(new Event("input"));
    expect(root.querySelector(".hilo-settings-category")).toBeNull();
    events.get("settings-hidden")?.({});
    const prepared = root.querySelector(".hilo-settings-category");
    expect(prepared).toBeTruthy();
    events.get("settings-reopened")?.({ payload: "general" });
    expect(root.querySelector(".hilo-settings-category")).toBe(prepared);
  } finally {
    window.dispatchEvent(new Event("pagehide"));
    root.remove();
  }
});
