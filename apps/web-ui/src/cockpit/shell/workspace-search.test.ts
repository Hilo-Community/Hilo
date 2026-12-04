// @vitest-environment happy-dom
import { HiloEditorView, InMemoryBinaryHostBridge, promptInputOf } from "@hilo/editor-cm6";
import { afterEach, describe, expect, it, vi } from "vitest";
import { CockpitDomController, createCockpitStoreBundle } from "../../index.js";
import type { CockpitSearchResultItem } from "../../stores/types.js";

const cleanups: Array<() => void> = [];
afterEach(() => {
  for (const cleanup of cleanups.splice(0)) cleanup();
});

const hit = (filePath: string): CockpitSearchResultItem => ({
  filePath,
  line: 1,
  snippet: filePath,
  freshness: "IndexedCommit",
  score: 1,
  secretsRedacted: 0,
});

describe("Workspace search", () => {
  it("shows the results of the latest search, even when an earlier one answers last", async () => {
    const root = document.createElement("div");
    document.body.appendChild(root);
    const pending = new Map<string, (results: CockpitSearchResultItem[]) => void>();
    const stores = createCockpitStoreBundle();
    const editorView = new HiloEditorView({
      initialDocumentId: "src/main.ts",
      initialContent: "",
      ipcChannel: new InMemoryBinaryHostBridge(),
    });
    stores.createChat({ title: "Recent session" });
    const openWorkspace = vi.fn(async () => null);
    const controller = new CockpitDomController({
      rootContainer: root,
      stores,
      editorView,
      openWorkspace,
      searchWorkspace: (query) =>
        new Promise((resolve) => {
          pending.set(query, resolve);
        }),
    });
    cleanups.push(() => {
      controller.destroy();
      editorView.destroy();
      root.remove();
    });
    root.querySelector<HTMLButtonElement>('button[data-section="search"]')?.click();
    expect(root.querySelector<HTMLDialogElement>(".hilo-search-dialog")?.open).toBe(true);
    expect(stores.zone1.getState().activeSection).toBe("sessions");
    expect(
      [...root.querySelectorAll(".hilo-search-suggestion")].map((row) => row.textContent),
    ).toEqual(["New session", "Open project…", "Recent session", "#1 Login UI"]);
    const filter = (name: string) =>
      root
        .querySelector<HTMLButtonElement>(`.hilo-search-filters [data-filter="${name}"]`)
        ?.click();
    filter("chats");
    expect(root.querySelector(".hilo-global-search-results")?.textContent).toContain(
      "Recent session",
    );
    expect(root.querySelector(".hilo-global-search-results")?.textContent).not.toContain(
      "New session",
    );
    filter("files");
    expect(root.querySelector(".hilo-global-search-results")?.textContent).not.toContain(
      "Recent session",
    );
    filter("all");
    const field = root.querySelector<HTMLElement>(".hilo-search-dialog-header .cm-content");
    const input = promptInputOf(field?.closest(".cm-editor") ?? null);
    if (!input || !field) throw new Error("search input missing");
    expect(document.activeElement).toBe(field);
    // Happy DOM dispatches selectionchange synchronously during focused CodeMirror updates.
    field.blur();
    const search = (query: string) => {
      input.setText(query);
      field.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
    };

    search("old");
    search("new");
    expect(root.querySelector(".hilo-search-suggestion")).toBeNull();
    pending.get("new")?.([hit("src/new.ts")]);
    await Promise.resolve();
    pending.get("old")?.([hit("src/old.ts")]);
    await Promise.resolve();

    const shown = stores.zone2.getState();
    expect(shown.searchQuery).toBe("new");
    expect(shown.searchResults.map((result) => result.filePath)).toEqual(["src/new.ts"]);

    input.setText("");
    const suggestions = root.querySelectorAll<HTMLButtonElement>(".hilo-search-suggestion");
    suggestions[1]?.click();
    expect(openWorkspace).toHaveBeenCalledOnce();
    expect(root.querySelector<HTMLDialogElement>(".hilo-search-dialog")?.open).toBe(false);
    root.querySelector<HTMLButtonElement>('button[data-section="search"]')?.click();
    const sessionCount = stores.zone3.getState().chats.length;
    root.querySelector<HTMLButtonElement>(".hilo-search-suggestion")?.click();
    expect(stores.zone3.getState().chats).toHaveLength(sessionCount + 1);
  });
});
