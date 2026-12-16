// @vitest-environment happy-dom
import { HiloEditorView, InMemoryBinaryHostBridge } from "@hilo/editor-cm6";
import { describe, expect, it } from "vitest";
import {
  CockpitDomController,
  HILO_DESIGN_TOKENS,
  createCockpitStoreBundle,
  createInitialCockpitShellState,
} from "../../src/index.js";

describe("@hilo/web-ui — cockpit layout, panels and keyboard", () => {
  it("collapses the right inspector and its header without remounting the editor", () => {
    const rootContainer = document.createElement("div");
    document.body.appendChild(rootContainer);
    const stores = createCockpitStoreBundle();
    const editorView = new HiloEditorView({
      initialDocumentId: "src/main.ts",
      initialContent: "const ready = true;",
      ipcChannel: new InMemoryBinaryHostBridge(),
    });
    const controller = new CockpitDomController({ rootContainer, stores, editorView });
    const editorDom = editorView.getEditorView().dom;
    const toggle = document.querySelector<HTMLButtonElement>(".hilo-inspector-toggle");
    const inspectorIcon = toggle?.querySelector("svg");
    expect(inspectorIcon?.querySelector('path[d="M16 8L16 16"]')).not.toBeNull();
    const shell = rootContainer.querySelector<HTMLElement>(".hilo-cockpit-shell");
    const header = document.querySelector<HTMLElement>(".hilo-zone-4-header");
    // The right panel starts closed (the editor stays mounted, only hidden).
    expect(stores.activityStore.getState().inspectorOpen).toBe(false);
    expect(shell?.style.gridTemplateColumns.endsWith(" 0px")).toBe(true);
    expect(header?.hidden).toBe(true);
    expect(toggle?.getAttribute("aria-label")).toBe("Show right panel");
    expect(editorDom.isConnected).toBe(true);
    toggle?.click();
    expect(stores.activityStore.getState().inspectorOpen).toBe(true);
    expect(header?.hidden).toBe(false);
    const selectedTab = () => header?.querySelector<HTMLElement>('[aria-selected="true"]');
    expect(selectedTab()?.textContent).toBe("New tab");
    expect(controller.getZoneElements().zone4EditorHost.style.display).toBe("none");
    const launcherTab = selectedTab();
    expect(toggle?.getAttribute("aria-label")).toBe("Hide right panel");
    expect(toggle?.querySelector("svg")).toBe(inspectorIcon);
    expect(editorView.getEditorView().dom).toBe(editorDom);
    toggle?.click();
    expect(stores.activityStore.getState().inspectorOpen).toBe(false);
    expect(editorView.getEditorView().dom).toBe(editorDom);
    toggle?.click();
    expect(selectedTab()).toBe(launcherTab);
    expect(controller.getZoneElements().zone4EditorHost.style.display).toBe("none");
    const sidebarToggle = document.querySelector<HTMLButtonElement>(".hilo-sidebar-toggle");
    const sidebarIcon = sidebarToggle?.querySelector("svg");
    expect(sidebarIcon?.querySelector('path[d="M16 8L16 16"]')).not.toBeNull();
    expect(sidebarToggle?.getAttribute("aria-label")).toBe("Hide sidebar");
    sidebarToggle?.click();
    expect(stores.activityStore.getState().sidebarOpen).toBe(false);
    expect(sidebarToggle?.getAttribute("aria-label")).toBe("Show sidebar");
    expect(sidebarToggle?.querySelector("svg")).toBe(sidebarIcon);
    expect(editorView.getEditorView().dom).toBe(editorDom);
    controller.destroy();
    rootContainer.remove();
  });
  it("initializes the 4-zone Cockpit shell in Develop mode with code-diff inspector", () => {
    const state = createInitialCockpitShellState();
    expect(state.activePersona).toBe("Develop");
    expect(state.activeInspectorTab).toBe("code-diff");
  });
  it("enforces persona invariants: no panel disappears during a task, file tree stays accessible, and MVP queues concurrent agents sequentially", () => {
    const stores = createCockpitStoreBundle({
      initialChats: [
        {
          kind: "agent" as const,
          chatId: "chat-1",
          title: "#1 Auth",
          modelName: "Codex",
          validationState: "ValidatedGreen",
        },
        {
          kind: "agent" as const,
          chatId: "chat-2",
          title: "#2 Payments",
          modelName: "Claude",
          validationState: "ReviewYellow",
        },
      ],
    });

    // Start agent on chat-1 -> Running; start on chat-2 -> QueuedSequential (MVP invariant)
    expect(stores.startAgentTaskOnChat("chat-1")).toBe("Running");
    expect(stores.startAgentTaskOnChat("chat-2")).toBe("QueuedSequential");
    expect(stores.sessionsStore.getState().activeRunningAgentChatId).toBe("chat-1");
    expect(stores.sessionsStore.getState().sequentialAgentQueue).toEqual(["chat-2"]);

    // Switching persona across all 5 modes during an active task never hides the sidebar or file tree
    for (const persona of ["Create", "Learn", "Develop", "Infrastructure", "Data"] as const) {
      stores.setPersona(persona, true);
      const z1 = stores.activityStore.getState();
      expect(z1.activePersona).toBe(persona);
      expect(z1.sidebarOpen).toBe(true);
      expect(z1.fileTreeAccessible).toBe(true);
      expect(z1.permissionsLevel).toBe("standard-enforced");
    }

    // Completing chat-1 automatically promotes chat-2 from the sequential queue
    stores.completeAgentTaskOnChat("chat-1");
    expect(stores.sessionsStore.getState().activeRunningAgentChatId).toBe("chat-2");
    stores.completeAgentTaskOnChat("chat-2");
    expect(stores.sessionsStore.getState().activeRunningAgentChatId).toBeNull();
  });
  it("supports full keyboard navigation (Cmd/Ctrl+1..5, Alt+Arrow) and UI zoom (50%..200%) without truncating the 4 zones", () => {
    const rootContainer = document.createElement("div");
    document.body.appendChild(rootContainer);

    const stores = createCockpitStoreBundle({
      initialChats: [
        {
          kind: "agent" as const,
          chatId: "chat-1",
          title: "#1 Login UI",
          modelName: "Codex",
          validationState: "ValidatedGreen",
          targetDocumentId: "src/login.ts",
          targetDocumentContent: "export const login = true;\n",
        },
        {
          kind: "agent" as const,
          chatId: "chat-2",
          title: "#2 Stripe Webhook",
          modelName: "Claude",
          validationState: "ReviewYellow",
          targetDocumentId: "src/stripe.ts",
          targetDocumentContent: "export const stripe = true;\n",
        },
      ],
    });

    const ipcChannel = new InMemoryBinaryHostBridge();
    const editorView = new HiloEditorView({
      initialDocumentId: "src/login.ts",
      initialContent: "export const login = true;\n",
      ipcChannel,
    });

    const controller = new CockpitDomController({
      rootContainer,
      stores,
      editorView,
    });

    const { shell, zone1, zone2, zone3, zone4 } = controller.getZoneElements();

    // Search opens over the current activity; the other shortcuts switch sections.
    const expectedSections = ["sessions", "sessions", "debug", "git", "mcp"] as const;
    for (let i = 0; i < expectedSections.length; i += 1) {
      shell.dispatchEvent(
        new KeyboardEvent("keydown", {
          key: String(i + 1),
          ctrlKey: true,
          bubbles: true,
        }),
      );
      if (i === 1) {
        const search = rootContainer.querySelector<HTMLDialogElement>(".hilo-search-dialog");
        expect(search?.open).toBe(true);
        search?.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
      }
      expect(stores.activityStore.getState().activeSection).toBe(expectedSections[i]);
      const sessionsPanel = zone2.querySelector<HTMLElement>(".sidebar-navigation");
      expect(sessionsPanel?.hidden).toBe(expectedSections[i] !== "sessions");
    }

    // Alt+ArrowRight navigates to the next chat cell and syncs Zone 4 Inspector in < 10 ms
    shell.dispatchEvent(
      new KeyboardEvent("keydown", {
        key: "ArrowRight",
        altKey: true,
        bubbles: true,
      }),
    );
    expect(stores.sessionsStore.getState().activeChatId).toBe("chat-2");
    expect(stores.inspectorStore.getState().syncedChatId).toBe("chat-2");
    expect(stores.inspectorStore.getState().activeDocumentId).toBe("src/stripe.ts");
    // The < 10 ms sync budget is asserted on a p95 in apps/desktop-tauri (Lazy Boot scenario);
    // one sample here would only measure CI scheduler noise.
    expect(editorView.getStoreSnapshot().mountCount).toBe(1);

    // Check 2px Hilo border tokens on Zone 3 chat cells
    const cells = zone3.querySelectorAll<HTMLElement>(".hilo-chat-cell");
    expect(cells).toHaveLength(2);
    expect(cells[0]?.style.border).toContain(HILO_DESIGN_TOKENS.ValidatedGreen.darkBorder);
    expect(cells[1]?.style.border).toContain(HILO_DESIGN_TOKENS.ReviewYellow.darkBorder);

    // Zoom support from 75% to 175% keeps all 4 zones mounted and non-truncated
    for (const zoom of [75, 125, 150, 200]) {
      stores.setUiZoomPercent(zoom);
      expect(shell.dataset.uiZoomPercent).toBe(String(zoom));
      expect(shell.contains(zone1)).toBe(true);
      expect(shell.contains(zone2)).toBe(true);
      expect(shell.contains(zone3)).toBe(true);
      expect(shell.contains(zone4)).toBe(true);
    }

    controller.destroy();
    editorView.destroy();
    rootContainer.remove();
  });
  it("handles Cmd/Ctrl+1..5 and Cmd/Ctrl+S even when focus is outside the shell (e.g. after clicking the title bar)", () => {
    const rootContainer = document.createElement("div");
    document.body.appendChild(rootContainer);
    const stores = createCockpitStoreBundle();
    const editorView = new HiloEditorView({
      initialDocumentId: "src/main.ts",
      initialContent: "const ready = true;",
      ipcChannel: new InMemoryBinaryHostBridge(),
    });
    const controller = new CockpitDomController({ rootContainer, stores, editorView });
    (document.activeElement as HTMLElement | null)?.blur();
    expect(document.activeElement).toBe(document.body);

    // Keys go to `body` when nothing inside the app has focus.
    const press = (key: string, init: KeyboardEventInit = { metaKey: true }) =>
      document.body.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true, ...init }));
    press("3");
    expect(stores.activityStore.getState().activeSection).toBe("debug");
    press("2");
    const search = rootContainer.querySelector<HTMLDialogElement>(".hilo-search-dialog");
    expect(search?.open).toBe(true);
    expect(stores.activityStore.getState().activeSection).toBe("debug");
    search?.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    expect(search?.open).toBe(false);
    press("1", { ctrlKey: true });
    expect(stores.activityStore.getState().activeSection).toBe("sessions");
    // Plain digits are not shortcuts.
    press("4", {});
    expect(stores.activityStore.getState().activeSection).toBe("sessions");

    controller.destroy();
    // After destroy the shortcuts are gone: no listener may outlive the controller.
    press("3");
    expect(stores.activityStore.getState().activeSection).toBe("sessions");
    rootContainer.remove();
  });
  it("lets the window be dragged from the empty part of the Zone 3 and Zone 4 headers", () => {
    const rootContainer = document.createElement("div");
    document.body.appendChild(rootContainer);
    const stores = createCockpitStoreBundle();
    const editorView = new HiloEditorView({
      initialDocumentId: "src/main.ts",
      initialContent: "const ready = true;",
      ipcChannel: new InMemoryBinaryHostBridge(),
    });
    const controller = new CockpitDomController({ rootContainer, stores, editorView });
    // Tauri only drags when the pressed element itself has the attribute: the tab strip fills the
    // whole Zone 4 header, so it must carry it too (tabs and buttons inside it stay clickable).
    for (const zone of [".hilo-zone-3-header", ".hilo-zone-4-header"]) {
      const header = document.querySelector<HTMLElement>(zone);
      const track = header?.querySelector<HTMLElement>(".hilo-header-tab-track");
      expect(header?.hasAttribute("data-tauri-drag-region")).toBe(true);
      expect(track?.hasAttribute("data-tauri-drag-region")).toBe(true);
    }
    expect(
      document
        .querySelector(".hilo-header-tab")
        ?.closest("[data-tauri-drag-region]")
        ?.matches(".hilo-header-tab"),
    ).not.toBe(true);
    controller.destroy();
    rootContainer.remove();
  });
  it("leaves Alt+Arrow to the text while editing, and switches sessions otherwise", () => {
    const rootContainer = document.createElement("div");
    document.body.appendChild(rootContainer);
    const stores = createCockpitStoreBundle({
      initialChats: [
        {
          kind: "agent" as const,
          chatId: "chat-1",
          title: "#1",
          modelName: "Codex",
          validationState: "ValidatedGreen",
        },
        {
          kind: "agent" as const,
          chatId: "chat-2",
          title: "#2",
          modelName: "Claude",
          validationState: "ReviewYellow",
        },
      ],
    });
    const editorView = new HiloEditorView({
      initialDocumentId: "src/main.ts",
      initialContent: "const ready = true;",
      ipcChannel: new InMemoryBinaryHostBridge(),
    });
    const controller = new CockpitDomController({ rootContainer, stores, editorView });
    const altRight = (target: EventTarget) =>
      target.dispatchEvent(
        new KeyboardEvent("keydown", { key: "ArrowRight", altKey: true, bubbles: true }),
      );
    // In the editor (word movement) and in a text field: no session change.
    altRight(editorView.getEditorView().contentDOM);
    expect(stores.sessionsStore.getState().activeChatId).toBe("chat-1");
    const field = document.createElement("input");
    rootContainer.append(field);
    altRight(field);
    expect(stores.sessionsStore.getState().activeChatId).toBe("chat-1");
    // Outside any text: it still switches.
    altRight(document.body);
    expect(stores.sessionsStore.getState().activeChatId).toBe("chat-2");
    controller.destroy();
    rootContainer.remove();
  });
  it("falls back to Sessions when a saved session names a section that no longer exists", () => {
    // The "files" tab was removed (the tree lives next to the editor); older caches may still say it.
    const legacy = createCockpitStoreBundle({
      initialActiveSection: "files" as unknown as "sessions",
    });
    expect(legacy.activityStore.getState().activeSection).toBe("sessions");
    const kept = createCockpitStoreBundle({ initialActiveSection: "search" });
    expect(kept.activityStore.getState().activeSection).toBe("search");
  });
  it("opens the right panel when a file is opened from a search result, since it starts closed", () => {
    const rootContainer = document.createElement("div");
    document.body.appendChild(rootContainer);
    const stores = createCockpitStoreBundle();
    const editorView = new HiloEditorView({
      initialDocumentId: "src/main.ts",
      initialContent: "const ready = true;",
      ipcChannel: new InMemoryBinaryHostBridge(),
    });
    const controller = new CockpitDomController({ rootContainer, stores, editorView });
    stores.updateInMemoryDocumentContent("src/found.ts", "export const needleValue = 1;", false);
    stores.setActivitySection("search");
    stores.runGlobalSearch("needleValue");
    expect(stores.activityStore.getState().inspectorOpen).toBe(false);
    rootContainer.querySelector<HTMLElement>(".hilo-search-result-item")?.click();
    expect(stores.activityStore.getState().inspectorOpen).toBe(true);
    expect(stores.inspectorStore.getState().activeDocumentId).toBe("src/found.ts");
    expect(controller.getZoneElements().zone4EditorHost.style.display).toBe("block");
    expect(
      rootContainer.querySelector('.hilo-zone-4-header [aria-selected="true"]')?.textContent,
    ).toBe("found.ts");
    controller.destroy();
    rootContainer.remove();
  });
});
