// @vitest-environment happy-dom
import { HiloEditorView, InMemoryBinaryHostBridge, promptInputOf } from "@hilo/editor-cm6";
import { describe, expect, it, vi } from "vitest";
import type { AcpEvent, AgentHandle, AgentHost } from "../../../src/agent/store.js";
import { isMacPlatform } from "../../../src/cockpit/panels/panel-shortcuts.js";
import {
  CockpitDomController,
  type CockpitDomControllerOptions,
  type WorkGroup,
  createCockpitStoreBundle,
  resolveGroupLayout,
} from "../../../src/index.js";
import { type LayoutNode, panelIds } from "../../../src/layout/layout-tree.js";
import type {
  AgentRegistryHost,
  InstalledAgent,
} from "../../../src/settings/agents/agent-registry.js";
import { UI_STRINGS } from "../../../src/ui/ui-strings.js";

/** Same fake `AgentHost` shape as `agent/agent.test.ts`: records the event callback to drive it. */
function fakeAgentHost() {
  let receive: (event: AcpEvent) => void = () => undefined;
  const handle: AgentHandle = {
    prompt: vi.fn(async () => undefined),
    cancel: vi.fn(async () => undefined),
    stop: vi.fn(async () => undefined),
    answer: vi.fn(async () => undefined),
  };
  const host: AgentHost = {
    start: vi.fn(async (_, onEvent) => {
      receive = onEvent;
      return handle;
    }),
  };
  return { host, handle, emit: (event: AcpEvent) => receive(event) };
}

/** The header + offers each locally installed agent. */
async function addSessionFromMenu(root: HTMLElement): Promise<void> {
  for (let i = 0; i < 10; i++) await Promise.resolve();
  root.querySelector<HTMLButtonElement>(".hilo-header-tab-add")?.click();
  const pick = (label: string) =>
    Array.from(document.querySelectorAll<HTMLButtonElement>(".hilo-new-panel-item"))
      .find((item) => item.textContent?.trim().startsWith(label))
      ?.click();
  pick("Codex");
}

describe("@hilo/web-ui — Zone 3 groups and sessions", () => {
  it("shows a terminal agent's title and icon across the cockpit", () => {
    const rootContainer = document.createElement("div");
    document.body.appendChild(rootContainer);
    const stores = createCockpitStoreBundle();
    stores.setProjectPath("/projects/Hilo");
    const chatId = stores.createChat({ kind: "terminal", title: "Terminal 2" });
    if (!chatId) throw new Error("Could not create the terminal");
    const editorView = new HiloEditorView({
      initialDocumentId: "main.ts",
      initialContent: "",
      ipcChannel: new InMemoryBinaryHostBridge(),
    });
    const controller = new CockpitDomController({ rootContainer, stores, editorView });
    try {
      const panelTitle = rootContainer.querySelector(
        `[data-chat-id="${chatId}"] .hilo-chat-cell-title`,
      );
      expect(panelTitle?.querySelector(".hilo-chat-cell-title-icon")?.hasAttribute("hidden")).toBe(
        true,
      );
      stores.setTerminalAgentStatus(chatId, "codex", true);
      expect(panelTitle?.lastElementChild?.textContent).toBe("Codex");
      stores.setTerminalAgentStatus(chatId, "codex", true, "Revisar el editor");
      expect(panelTitle?.lastElementChild?.textContent).toBe("Revisar el editor");
      expect(panelTitle?.querySelector(".hilo-chat-cell-title-icon svg")).not.toBeNull();
      expect(
        rootContainer.querySelector(".hilo-header-tab[aria-selected='true']")?.textContent,
      ).toContain("Revisar el editor");
      expect(rootContainer.querySelector(".sidebar-sessions")?.textContent).toContain(
        "Revisar el editor",
      );
      stores.setTerminalAgentStatus(chatId, "claude", false, "Ajustar el panel");
      expect(panelTitle?.lastElementChild?.textContent).toBe("Ajustar el panel");
      stores.setTerminalAgentStatus(chatId, "agy", true);
      expect(panelTitle?.lastElementChild?.textContent).toBe("Antigravity");
      expect(panelTitle?.querySelector(".hilo-chat-cell-title-icon svg")).not.toBeNull();
      stores.setTerminalAgentStatus(chatId, "agy", false, "Hoy es tu día de suerte");
      expect(panelTitle?.lastElementChild?.textContent).toBe("Hoy es tu día de suerte");
      stores.renameChat(chatId, "Mi terminal");
      expect(panelTitle?.lastElementChild?.textContent).toBe("Mi terminal");
      stores.setTerminalAgentStatus(chatId, null, false);
      expect(panelTitle?.lastElementChild?.textContent).toBe("Mi terminal");
      expect(panelTitle?.querySelector(".hilo-chat-cell-title-icon")?.hasAttribute("hidden")).toBe(
        true,
      );
    } finally {
      controller.destroy();
      editorView.destroy();
      rootContainer.remove();
    }
  });

  it("keeps work groups separate when changing project folders", () => {
    const stores = createCockpitStoreBundle();
    stores.setProjectPath("/projects/one");
    stores.createWorkGroup("Authentication");
    stores.setProjectPath("/projects/two");
    expect(stores.navigation.getState().groups.map((group) => group.title)).toEqual(["Workspace"]);
    stores.createWorkGroup("Website");
    stores.setProjectPath("/projects/one");
    expect(stores.navigation.getState().groups.map((group) => group.title)).toEqual([
      "Workspace",
      "Authentication",
    ]);
  });
  it("shows project controls only in Chats and selects group tabs without remounting the editor", () => {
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
    const controls = rootContainer.querySelector(".sidebar-project-controls");
    // "Open project" plus the filter and more buttons of the Projects header.
    expect(controls?.querySelectorAll("button")).toHaveLength(3);
    expect(controls?.querySelector(".sidebar-section-label")?.textContent).toBe("Projects");
    expect(controls?.querySelector("button")?.disabled).toBe(true);
    expect(controls?.querySelector("button")?.textContent).toBe("Open project");
    for (const section of ["git", "debug", "mcp"] as const) {
      stores.setActivitySection(section);
      expect((controls as HTMLElement).hidden).toBe(true);
    }
    stores.setActivitySection("sessions");
    expect((controls as HTMLElement).hidden).toBe(false);
    stores.createWorkGroup("Authentication");
    expect(stores.navigation.getState().groups.at(-1)?.title).toBe("Authentication");
    // The header lists the sessions of the active group; a new, empty group has none.
    expect(rootContainer.querySelectorAll(".hilo-zone-3-header .hilo-header-tab")).toHaveLength(0);
    expect(rootContainer.querySelector(".hilo-header-tab-add")).not.toBeNull();
    expect(rootContainer.querySelectorAll(".hilo-chat-cell")).toHaveLength(0);
    rootContainer
      .querySelector<HTMLButtonElement>('button[data-group-id="initial-group"]')
      ?.click();
    expect(rootContainer.querySelectorAll(".hilo-chat-cell")).toHaveLength(1);
    stores.setProjectPath("/projects/Hilo");
    const projectRow = rootContainer.querySelector<HTMLButtonElement>(".sidebar-group-toggle");
    expect(rootContainer.querySelector(".sidebar-row--group .sidebar-row-title")?.textContent).toBe(
      "Workspace",
    );
    expect(projectRow?.querySelector(".sidebar-group-icon svg")).not.toBeNull();
    expect(projectRow?.lastElementChild?.className).toBe("sidebar-chevron");
    projectRow?.click();
    expect(
      rootContainer.querySelector(".sidebar-group-toggle")?.getAttribute("aria-expanded"),
    ).toBe("false");
    expect(rootContainer.querySelector<HTMLElement>(".sidebar-sessions")?.hidden).toBe(true);
    rootContainer.querySelector<HTMLButtonElement>(".sidebar-group-toggle")?.click();
    expect(rootContainer.querySelector<HTMLElement>(".sidebar-sessions")?.hidden).toBe(false);
    expect(editorView.getEditorView().dom).toBe(editorDom);
    expect(rootContainer.contains(editorDom)).toBe(true);
    controller.destroy();
    editorView.destroy();
    rootContainer.remove();
  });
  it("shows every session of a tab at once, marks the selected one and keeps panels across tab switches", () => {
    const root = document.createElement("div");
    document.body.appendChild(root);
    const stores = createCockpitStoreBundle({
      initialChats: [
        {
          kind: "agent" as const,
          chatId: "a",
          title: "Implement",
          modelName: "Codex",
          validationState: "UnchangedBlue",
        },
        {
          kind: "agent" as const,
          chatId: "b",
          title: "Review",
          modelName: "Claude",
          validationState: "UnchangedBlue",
        },
      ],
    });
    const editorView = new HiloEditorView({
      initialDocumentId: "src/main.ts",
      initialContent: "const ready = true;",
      ipcChannel: new InMemoryBinaryHostBridge(),
    });
    const controller = new CockpitDomController({ rootContainer: root, stores, editorView });
    const cells = () => Array.from(root.querySelectorAll<HTMLElement>(".hilo-chat-cell"));
    expect(cells().map((cell) => cell.dataset.chatId)).toEqual(["a", "b"]);
    stores.selectChat("b");
    expect(cells().find((cell) => cell.dataset.active === "true")?.dataset.chatId).toBe("b");
    stores.createWorkGroup("Other");
    expect(cells()).toHaveLength(0);
    stores.selectWorkGroup("initial-group");
    expect(cells().map((cell) => cell.dataset.chatId)).toEqual(["a", "b"]);
    expect(editorView.getStoreSnapshot().mountCount).toBe(1);
    controller.destroy();
    editorView.destroy();
    root.remove();
  });
  it("lays out any number of panels from the tab layout without rebuilding on streaming updates", () => {
    const root = document.createElement("div");
    document.body.appendChild(root);
    const chats = Array.from({ length: 12 }, (_, i) => ({
      kind: "agent" as const,
      chatId: `c${i}`,
      title: `Chat ${i}`,
      modelName: "Codex",
      validationState: "UnchangedBlue" as const,
    }));
    const stores = createCockpitStoreBundle({ initialChats: chats });
    const editorView = new HiloEditorView({
      initialDocumentId: "src/main.ts",
      initialContent: "const ready = true;",
      ipcChannel: new InMemoryBinaryHostBridge(),
    });
    const controller = new CockpitDomController({ rootContainer: root, stores, editorView });
    const cells = () => Array.from(root.querySelectorAll<HTMLElement>(".hilo-chat-cell"));
    expect(cells()).toHaveLength(12);
    const rootLayout = root.querySelector<HTMLElement>(".hilo-layout-root");
    const firstCell = cells()[0];
    expect(rootLayout?.classList.contains("hilo-layout-split")).toBe(true);

    // Streaming-style state changes update cells in place: same split containers, same cells.
    stores.sessionsStore.setState((prev) => ({
      ...prev,
      terminalLogsByChatId: { ...prev.terminalLogsByChatId, c3: ["[stdout] building…"] },
    }));
    expect(root.querySelector(".hilo-layout-root")).toBe(rootLayout);
    expect(cells()[0]).toBe(firstCell);

    // Closing a panel changes the shape: the others keep their DOM nodes.
    stores.closeChat("c5");
    expect(cells()).toHaveLength(11);
    expect(cells()[0]).toBe(firstCell);
    expect(cells().some((cell) => cell.dataset.chatId === "c5")).toBe(false);

    // Every split distributes the whole space.
    for (const split of root.querySelectorAll<HTMLElement>(".hilo-layout-split")) {
      // The separators over the boundaries take no room and have no size of their own.
      const total = Array.from(split.children)
        .filter((child) => !child.classList.contains("hilo-layout-handle"))
        .reduce((sum, child) => sum + Number.parseFloat((child as HTMLElement).style.flex), 0);
      expect(total).toBeCloseTo(1);
    }
    expect(editorView.getStoreSnapshot().mountCount).toBe(1);
    controller.destroy();
    editorView.destroy();
    root.remove();
  });
  it("honours a stored layout for a tab and recovers from a corrupted or outdated one", () => {
    const chats = ["a", "b", "c"].map((chatId) => ({
      kind: "agent" as const,
      chatId,
      title: chatId,
      modelName: "Codex",
      validationState: "UnchangedBlue" as const,
    }));
    const stores = createCockpitStoreBundle({ initialChats: chats });
    const group = () => stores.navigation.getState().groups[0] as WorkGroup;

    stores.setWorkGroupLayout("initial-group", {
      kind: "split",
      direction: "column",
      sizes: [0.7, 0.3],
      children: [
        { kind: "panel", id: "c" },
        {
          kind: "split",
          direction: "row",
          sizes: [0.5, 0.5],
          children: [
            { kind: "panel", id: "a" },
            { kind: "panel", id: "b" },
          ],
        },
      ],
    });
    expect(panelIds(resolveGroupLayout(group()))).toEqual(["c", "a", "b"]);

    // Outdated: a panel that no longer exists is dropped and a new chat is placed automatically.
    stores.closeChat("a");
    expect(panelIds(resolveGroupLayout(group())).sort()).toEqual(["b", "c"]);

    // Corrupted (e.g. from a damaged saved session): falls back to an automatic layout.
    stores.setWorkGroupLayout("initial-group", { kind: "split", children: 5 } as never);
    expect(panelIds(resolveGroupLayout(group())).sort()).toEqual(["b", "c"]);
    stores.setWorkGroupLayout("nope", null);
    expect(stores.navigation.getState().groups).toHaveLength(1);
  });
  function mount(
    nativeChat?: CockpitDomControllerOptions["nativeChat"],
    openSettingsWindow?: CockpitDomControllerOptions["openSettingsWindow"],
  ) {
    const root = document.createElement("div");
    document.body.appendChild(root);
    const chat = (chatId: string) => ({
      kind: "agent" as const,
      chatId,
      title: chatId,
      modelName: "Codex",
      validationState: "UnchangedBlue" as const,
    });
    const stores = createCockpitStoreBundle({ initialChats: [chat("a"), chat("b")] });
    const editorView = new HiloEditorView({
      initialDocumentId: "src/main.ts",
      initialContent: "const ready = true;",
      ipcChannel: new InMemoryBinaryHostBridge(),
    });
    const controller = new CockpitDomController({
      rootContainer: root,
      stores,
      editorView,
      ...(nativeChat ? { nativeChat } : {}),
      ...(openSettingsWindow ? { openSettingsWindow } : {}),
      agentRegistryHost: {
        list: async () => ({
          agents: [],
          installed: [
            {
              id: "codex-acp@1",
              agentId: "codex-acp",
              name: "Codex",
              version: "1",
              distribution: "npm",
            },
          ],
          origin: "saved",
          refreshError: null,
        }),
        install: async () => null,
        uninstall: async () => {},
      },
    });
    const cells = () => Array.from(root.querySelectorAll<HTMLElement>(".hilo-chat-cell"));
    const cleanup = () => {
      controller.destroy();
      editorView.destroy();
      root.remove();
    };
    return { root, stores, cells, editorView, cleanup };
  }

  it("sends a local chat turn through the shared composer and keeps the result in the right thread", async () => {
    const send = vi.fn(async () => "Local answer");
    const { root, stores, cleanup } = mount({ send, cancel: vi.fn(async () => {}) });
    root.querySelector<HTMLButtonElement>(".hilo-header-tab-add")?.click();
    const entry = [...document.querySelectorAll<HTMLButtonElement>(".hilo-new-panel-item")].find(
      (item) => item.textContent?.trim() === UI_STRINGS.chat.localChat,
    );
    entry?.click();
    const chatId = stores.sessionsStore.getState().activeChatId;
    expect(chatId).not.toBe("a");
    const cell = root.querySelector(`[data-chat-id="${chatId}"].hilo-chat-cell`);
    promptInputOf(cell?.querySelector(".hilo-agent-composer .cm-editor") ?? null)?.setText("Hello");
    cell?.querySelector("form")?.dispatchEvent(new Event("submit", { cancelable: true }));
    await vi.waitFor(() =>
      expect(stores.sessionsStore.getState().messagesByChatId[chatId]).toMatchObject([
        { role: "user", content: "Hello" },
        { role: "assistant", content: "Local answer" },
      ]),
    );
    expect(send).toHaveBeenCalledExactlyOnceWith(expect.any(String), [
      { role: "user", content: "Hello" },
    ]);
    expect(stores.sessionsStore.getState().messagesByChatId.a).toEqual([]);
    cleanup();
  });

  it("shows an Open Agents Settings action on missing local chat model errors without breaking the composer", async () => {
    let fireChanged: (() => void) | undefined;
    const send = vi
      .fn<NonNullable<CockpitDomControllerOptions["nativeChat"]>["send"]>()
      .mockRejectedValueOnce("Ollama: model 'qwen2.5-coder:1.5b' not found")
      .mockResolvedValueOnce("Ready now");
    const openSettingsWindow = vi.fn(async () => undefined);
    const { root, stores, editorView, cleanup } = mount(
      {
        send,
        cancel: vi.fn(async () => undefined),
        onStatusChanged: (listener) => {
          fireChanged = listener;
          return () => {
            fireChanged = undefined;
          };
        },
      },
      openSettingsWindow,
    );
    root.querySelector<HTMLButtonElement>(".hilo-header-tab-add")?.click();
    const entry = [...document.querySelectorAll<HTMLButtonElement>(".hilo-new-panel-item")].find(
      (item) => item.textContent?.trim() === UI_STRINGS.chat.localChat,
    );
    entry?.click();
    const chatId = stores.sessionsStore.getState().activeChatId;
    const cell = root.querySelector(`[data-chat-id="${chatId}"].hilo-chat-cell`);
    const submit = (text: string) => {
      promptInputOf(cell?.querySelector(".hilo-agent-composer .cm-editor") ?? null)?.setText(text);
      cell?.querySelector("form")?.dispatchEvent(new Event("submit", { cancelable: true }));
    };

    submit("Hi");
    await vi.waitFor(() => {
      const status = cell?.querySelector<HTMLElement>(".hilo-agent-status");
      expect(status?.hidden).toBe(false);
      expect(status?.textContent).toContain("model 'qwen2.5-coder:1.5b' not found");
    });

    const openBtn = cell?.querySelector<HTMLButtonElement>(
      'button[data-action="open-agents-settings"]',
    );
    expect(openBtn?.textContent).toBe("Open Agents Settings");
    openBtn?.click();
    expect(openSettingsWindow).toHaveBeenCalledWith("agents");

    // Once the model is installed in Settings, local-ai-changed clears the stale error banner.
    fireChanged?.();
    expect(cell?.querySelector<HTMLElement>(".hilo-agent-status")?.hidden).toBe(true);

    // Composer remains operational and editor was never remounted.
    submit("Try again");
    await vi.waitFor(() =>
      expect(stores.sessionsStore.getState().messagesByChatId[chatId]?.at(-1)).toMatchObject({
        role: "assistant",
        content: "Ready now",
      }),
    );
    expect(stores.sessionsStore.getState().messagesByChatId.a).toEqual([]);
    expect(editorView.getStoreSnapshot().mountCount).toBe(1);
    cleanup();
  });

  it("creates sessions from the header + and from each panel's split buttons", async () => {
    const { root, stores, cells, editorView, cleanup } = mount();
    await addSessionFromMenu(root);
    const agentChatId = stores.sessionsStore.getState().activeChatId;
    expect(agentChatId).toMatch(/^[0-9a-f-]{36}$/);
    expect(cells().map((cell) => cell.dataset.chatId)).toContain(agentChatId);

    const cellA = cells().find((c) => c.dataset.chatId === "a") as HTMLElement;
    cellA.querySelector<HTMLButtonElement>(".hilo-split-right")?.click();
    cellA.querySelector<HTMLButtonElement>(".hilo-split-down")?.click();
    expect(cells()).toHaveLength(5);
    // Acting on a panel's button must not also select that panel through its header.
    expect(stores.sessionsStore.getState().activeChatId).toBe("chat-5");
    expect(editorView.getStoreSnapshot().mountCount).toBe(1);
    cleanup();
  });

  it("badges the sidebar and header tab while an agent waits for a permission, then once it " +
    "finishes, clearing on focus", async () => {
    // `AgentStore` batches enqueued events on `requestAnimationFrame`; stub it so the test
    // controls exactly when a batch is flushed (same pattern as `agent/agent.test.ts`).
    const frames: FrameRequestCallback[] = [];
    vi.stubGlobal("requestAnimationFrame", (cb: FrameRequestCallback) => {
      frames.push(cb);
      return frames.length;
    });
    const flush = () => {
      for (const frame of frames.splice(0)) frame(16);
    };
    const settle = async () => {
      for (let i = 0; i < 10; i++) await Promise.resolve();
    };

    const fake = fakeAgentHost();
    let open = (_agent: InstalledAgent) => {};
    const registry: AgentRegistryHost = {
      list: async () => ({ agents: [], installed: [], origin: "saved", refreshError: null }),
      install: async () => null,
      uninstall: async () => {},
      onOpenRequested: (listener) => {
        open = listener;
        return () => {};
      },
    };
    const root = document.createElement("div");
    document.body.appendChild(root);
    const stores = createCockpitStoreBundle();
    const editorView = new HiloEditorView({
      initialDocumentId: "src/main.ts",
      initialContent: "",
      ipcChannel: new InMemoryBinaryHostBridge(),
    });
    const controller = new CockpitDomController({
      rootContainer: root,
      stores,
      editorView,
      agentHost: fake.host,
      agentRegistryHost: registry,
    });
    open({
      id: "claude-acp@1",
      agentId: "claude-acp",
      name: "Claude Agent",
      version: "1",
      distribution: "npm",
    });
    await settle();
    const chatId = stores.sessionsStore.getState().chats.at(-1)?.chatId ?? "";
    const tabDot = () =>
      root.querySelector<HTMLElement>(
        `.hilo-header-tab[data-chat-id="${chatId}"] .hilo-header-tab-status-dot`,
      );
    expect(tabDot()?.hidden).toBe(true);

    fake.emit({ type: "message", role: "user", text: "do it" });
    flush();
    expect(tabDot()?.hidden).toBe(false);
    expect(tabDot()?.dataset.status).toBe("running");
    expect(tabDot()?.querySelector("svg")).not.toBeNull();

    fake.emit({ type: "permission", id: "p1", reason: "run a command", options: [] });
    flush();
    expect(tabDot()?.hidden).toBe(false);
    expect(tabDot()?.dataset.status).toBe("waiting");

    // Answering the permission goes back to "running": the turn keeps going, it is not done yet.
    const allow = Array.from(
      root.querySelectorAll<HTMLButtonElement>(".hilo-agent-permission-actions button"),
    ).find((b) => b.textContent === UI_STRINGS.agent.allow);
    allow?.click();
    await settle();
    expect(tabDot()?.dataset.status).toBe("running");

    fake.emit({ type: "update", update: { sessionUpdate: "turn_complete" } });
    flush();
    expect(tabDot()?.hidden).toBe(false);
    expect(tabDot()?.dataset.status).toBe("done");

    // Looking at the chat dismisses its badge.
    stores.selectChat(chatId);
    expect(tabDot()?.hidden).toBe(true);

    vi.unstubAllGlobals();
    controller.destroy();
    editorView.destroy();
    root.remove();
  });

  it("with no project open the sidebar lists nothing and the empty group offers to open one", async () => {
    const root = document.createElement("div");
    document.body.appendChild(root);
    const stores = createCockpitStoreBundle({ initialChats: [] });
    const editorView = new HiloEditorView({
      initialDocumentId: "src/main.ts",
      initialContent: "",
      ipcChannel: new InMemoryBinaryHostBridge(),
    });
    const openWorkspace = vi.fn(async () => null);
    const controller = new CockpitDomController({
      rootContainer: root,
      stores,
      editorView,
      openWorkspace,
    });
    expect(root.querySelectorAll(".sidebar-project")).toHaveLength(0);
    const visible = Array.from(
      root.querySelectorAll<HTMLButtonElement>(".hilo-group-empty-add"),
    ).filter((button) => !button.hidden);
    expect(visible.map((button) => button.textContent)).toEqual(["Open project"]);
    visible[0]?.click();
    expect(openWorkspace).toHaveBeenCalledOnce();

    // Once a project is open its empty group offers a session again.
    stores.setProjectPath("/projects/one");
    expect(root.querySelectorAll(".sidebar-project")).toHaveLength(1);
    expect(
      Array.from(root.querySelectorAll<HTMLButtonElement>(".hilo-group-empty-add"))
        .filter((button) => !button.hidden)
        .map((button) => button.textContent),
    ).toEqual(["New session"]);

    controller.destroy();
    editorView.destroy();
    root.remove();
  });

  it("a panel dragged by its header lands on an edge of another panel, or swaps with it", () => {
    const { root, stores, cells, cleanup } = mount();
    const layout = () =>
      resolveGroupLayout(
        stores.navigation.getState().groups.find((g) => g.id === "initial-group") as never,
      );
    const cell = (id: string) => cells().find((c) => c.dataset.chatId === id) as HTMLElement;
    const header = (id: string) =>
      cell(id).querySelector<HTMLElement>(".hilo-chat-cell-header") as HTMLElement;
    const grid = root.querySelector<HTMLElement>(".hilo-zone-3-grid") as HTMLElement;
    const pointer = (type: string, target: HTMLElement, x: number, y: number) =>
      target.dispatchEvent(
        Object.assign(
          new MouseEvent(type, {
            bubbles: true,
            cancelable: true,
            clientX: x,
            clientY: y,
            button: 0,
          }),
          {
            pointerId: 1,
          },
        ),
      );
    // The pointer is over `b`, which is 100x100 at the origin (happy-dom has no layout).
    document.elementFromPoint = () => cell("b");
    cell("b").getBoundingClientRect = () =>
      ({ left: 0, top: 0, width: 100, height: 100, right: 100, bottom: 100 }) as DOMRect;

    // Only the drag handle suppresses native selection, even before the first move.
    expect(pointer("pointerdown", cell("a"), 50, 50)).toBe(true);
    const button = header("a").querySelector("button") as HTMLButtonElement;
    expect(pointer("pointerdown", button, 50, 50)).toBe(true);
    expect(pointer("pointerdown", header("a"), 50, 50)).toBe(false);
    pointer("pointermove", header("a"), 52, 51);
    expect(grid.dataset.dragging).toBeUndefined();
    pointer("pointerup", header("a"), 52, 51);
    expect(panelIds(layout())).toEqual(["a", "b"]);

    // Dropped near the bottom edge of `b`: `a` goes under `b`.
    pointer("pointerdown", header("a"), 50, 50);
    pointer("pointermove", header("a"), 50, 95);
    expect(grid.dataset.dragging).toBe("a");
    expect(cell("a").dataset.dragging).toBe("true");
    const indicator = cell("b").querySelector<HTMLElement>(".hilo-drop-indicator");
    expect(indicator?.dataset.zone).toBe("bottom");
    pointer("pointerup", header("a"), 50, 95);
    expect(grid.dataset.dragging).toBeUndefined();
    expect(root.querySelector(".hilo-drop-indicator")).toBeNull();
    const moved = layout();
    expect(moved?.kind).toBe("split");
    expect(moved?.kind === "split" && moved.direction).toBe("column");
    expect(panelIds(moved)).toEqual(["b", "a"]);

    // Dropped in the middle of `b`: the two exchange places.
    pointer("pointerdown", header("a"), 50, 50);
    pointer("pointermove", header("a"), 50, 60);
    expect(cell("b").querySelector<HTMLElement>(".hilo-drop-indicator")?.dataset.zone).toBe(
      "center",
    );
    pointer("pointerup", header("a"), 50, 60);
    const swapped = layout();
    expect(panelIds(swapped)).toEqual(["a", "b"]);
    expect(swapped?.kind === "split" && swapped.direction).toBe("column");
    cleanup();
  });

  it("closes a session from its panel menu, the last one too", () => {
    const { stores, cells, cleanup } = mount();
    // The three dots open the panel's menu; "Close session" is its last entry.
    const close = (id: string) => {
      const cell = cells().find((c) => c.dataset.chatId === id);
      cell?.querySelector<HTMLButtonElement>(".hilo-panel-menu")?.click();
      return [...(cell?.querySelectorAll<HTMLButtonElement>(".sidebar-menu-item") ?? [])].find(
        (item) => item.querySelector(".sidebar-menu-label")?.textContent === "Close session",
      );
    };
    expect(cells()[0]?.querySelector(".hilo-close-panel")).toBeNull();
    close("b")?.click();
    expect(cells().map((c) => c.dataset.chatId)).toEqual(["a"]);
    const last = close("a");
    expect(last?.disabled).toBe(false);
    last?.click();
    expect(stores.sessionsStore.getState().chats).toHaveLength(0);
    expect(cells()).toHaveLength(0);
    expect(document.querySelector(".hilo-group-empty")).not.toBeNull();
    cleanup();
  });

  it("shows the shortcuts in the panel menu, and the close shortcut closes the active panel", () => {
    const { stores, cells, cleanup } = mount();
    const cell = cells().find((c) => c.dataset.chatId === "b");
    cell?.querySelector<HTMLButtonElement>(".hilo-panel-menu")?.click();
    const hints = [...(cell?.querySelectorAll(".sidebar-menu-hint") ?? [])].map(
      (hint) => hint.textContent,
    );
    expect(hints.some((hint) => hint?.endsWith("W"))).toBe(true);
    stores.selectChat("b");
    // Option changes the typed character on macOS: the shortcut is read from the key's code.
    const press = (code: string, mods: KeyboardEventInit) =>
      document.dispatchEvent(new KeyboardEvent("keydown", { code, key: "∑", ...mods }));
    const primary = isMacPlatform(document) ? { metaKey: true } : { ctrlKey: true };
    // Without Option/Alt, or with Shift, it is not the shortcut.
    press("KeyW", primary);
    press("KeyW", { ...primary, altKey: true, shiftKey: true });
    expect(cells().map((c) => c.dataset.chatId)).toEqual(["a", "b"]);
    press("KeyW", { ...primary, altKey: true });
    expect(cells().map((c) => c.dataset.chatId)).toEqual(["a"]);
    cleanup();
  });

  it("disables the creation buttons, with an explanation, when no panel fits", () => {
    const { root, stores, cells, cleanup } = mount();
    stores.setPanelArea({ widthPx: 440, heightPx: 270 });
    // Any state change refreshes the buttons (in the app the ResizeObserver also does).
    stores.sessionsStore.setState((prev) => ({ ...prev }));
    const add = root.querySelector<HTMLButtonElement>(".hilo-header-tab-add");
    expect(add?.disabled).toBe(true);
    expect(add?.title).toBe("No room for another panel");
    const cellA = cells()[0] as HTMLElement;
    expect(cellA.querySelector<HTMLButtonElement>(".hilo-split-down")?.disabled).toBe(true);
    add?.click();
    expect(cells()).toHaveLength(2);

    stores.setPanelArea({ widthPx: 1400, heightPx: 900 });
    stores.sessionsStore.setState((prev) => ({ ...prev }));
    expect(add?.disabled).toBe(false);
    expect(add?.title).toBe("New session");
    expect(cellA.querySelector<HTMLButtonElement>(".hilo-split-down")?.disabled).toBe(false);
    cleanup();
  });

  it("offers a New session button in an empty tab and a + on every sidebar group", () => {
    const { root, stores, cells, cleanup } = mount();
    stores.createWorkGroup("Other");
    expect(cells()).toHaveLength(0);
    root.querySelector<HTMLButtonElement>(".hilo-group-empty-add")?.click();
    expect(cells()).toHaveLength(1);
    expect(stores.navigation.getState().groups[1]?.chatIds).toHaveLength(1);

    const initialRow = root.querySelector<HTMLElement>(
      '.sidebar-group[data-group-id="initial-group"]',
    );
    initialRow?.querySelector<HTMLButtonElement>(".sidebar-add")?.click();
    expect(stores.navigation.getState().groups[0]?.chatIds).toHaveLength(3);
    // Adding through the sidebar also activates that group and shows its new session.
    expect(stores.navigation.getState().activeGroupId).toBe("initial-group");
    expect(initialRow?.querySelectorAll(".sidebar-row--session")).toHaveLength(3);
    cleanup();
  });
  it("shows one header tab per session of the active group instead of the group name", async () => {
    const { root, stores, cells, cleanup } = mount();
    const tabs = () =>
      Array.from(root.querySelectorAll<HTMLElement>(".hilo-zone-3-header .hilo-header-tab"));
    expect(tabs().map((tab) => tab.dataset.chatId)).toEqual(["a", "b"]);
    expect(tabs()[1]?.textContent).toContain("b");
    expect(root.querySelector(".hilo-zone-3-header")?.textContent).not.toContain("Workspace");
    expect(root.querySelector(".hilo-work-group-tab")).toBeNull();

    tabs()[0]?.click();
    expect(stores.sessionsStore.getState().activeChatId).toBe("a");
    expect(tabs()[0]?.getAttribute("aria-selected")).toBe("true");
    expect(tabs()[1]?.getAttribute("aria-selected")).toBe("false");

    // New sessions appear as tabs as they are created; closing one removes its tab and panel.
    await addSessionFromMenu(root);
    const agentChatId = stores.sessionsStore.getState().activeChatId;
    expect(tabs().map((tab) => tab.dataset.chatId)).toEqual(["a", "b", agentChatId]);
    expect(tabs()[2]?.getAttribute("aria-selected")).toBe("true");
    tabs()[1]?.querySelector<HTMLButtonElement>(".hilo-header-tab-close")?.click();
    expect(tabs().map((tab) => tab.dataset.chatId)).toEqual(["a", agentChatId]);
    expect(cells().map((cell) => cell.dataset.chatId)).not.toContain("b");

    // Another group shows its own sessions.
    stores.createWorkGroup("Other");
    expect(tabs()).toHaveLength(0);
    stores.selectWorkGroup("initial-group");
    expect(tabs()).toHaveLength(2);
    cleanup();
  });
  it("places the + right after the strip, outside the part that scrolls", () => {
    const { root, stores, cleanup } = mount();
    const header = root.querySelector<HTMLElement>(".hilo-zone-3-header") as HTMLElement;
    const track = header.querySelector<HTMLElement>('[role="tablist"]') as HTMLElement;
    const add = header.querySelector<HTMLElement>(".hilo-header-tab-add") as HTMLElement;
    expect(track.nextElementSibling).toBe(add);
    for (let i = 0; i < 6; i += 1) stores.createChat();
    expect(track.querySelectorAll(".hilo-header-tab")).toHaveLength(8);
    expect(track.contains(add)).toBe(false);
    expect(track.nextElementSibling).toBe(add);
    cleanup();
  });

  it("shows what the selected group has, not another project's group with the same name", () => {
    const { root, stores, cells, cleanup } = mount();
    const headerTabs = () =>
      Array.from(root.querySelectorAll<HTMLElement>(".hilo-zone-3-header .hilo-header-tab"));
    const emptyShown = () => root.querySelector<HTMLElement>(".hilo-group-empty") !== null;

    // Every project starts with a group "Workspace" that has the same id: only its content differs.
    stores.setProjectPath("/projects/videos");
    expect(cells().map((c) => c.dataset.chatId)).toEqual(["a", "b"]);
    expect(headerTabs()).toHaveLength(2);

    stores.setProjectPath("/projects/screenshots");
    expect(stores.navigation.getState().groups[0]?.chatIds).toEqual([]);
    expect(cells()).toHaveLength(0);
    expect(headerTabs()).toHaveLength(0);
    expect(emptyShown()).toBe(true);

    stores.setProjectPath("/projects/videos");
    expect(cells().map((c) => c.dataset.chatId)).toEqual(["a", "b"]);
    expect(headerTabs()).toHaveLength(2);
    cleanup();
  });

  describe("separators between panels", () => {
    function setup(ids: readonly string[] = ["a", "b"]) {
      const root = document.createElement("div");
      document.body.appendChild(root);
      const stores = createCockpitStoreBundle({
        initialChats: ids.map((chatId) => ({
          kind: "agent" as const,
          chatId,
          title: chatId,
          modelName: "Codex",
          validationState: "UnchangedBlue" as const,
        })),
      });
      const editorView = new HiloEditorView({
        initialDocumentId: "src/main.ts",
        initialContent: "const ready = true;",
        ipcChannel: new InMemoryBinaryHostBridge(),
      });
      const controller = new CockpitDomController({ rootContainer: root, stores, editorView });
      const handles = () => Array.from(root.querySelectorAll<HTMLElement>(".hilo-layout-handle"));
      // The layout has no size in a test DOM: give every split one (1000 x 600).
      for (const split of root.querySelectorAll<HTMLElement>(".hilo-layout-split")) {
        split.getBoundingClientRect = () => ({ width: 1000, height: 600 }) as DOMRect;
      }
      const sizes = () => {
        const group = stores.navigation.getState().groups[0] as WorkGroup;
        const layout = resolveGroupLayout(group);
        return layout?.kind === "split" ? layout.sizes : [];
      };
      const pointer = (target: HTMLElement, type: string, x: number, y = 0) => {
        const event = new MouseEvent(type, { clientX: x, clientY: y, bubbles: true });
        Object.defineProperty(event, "pointerId", { value: 1 });
        target.dispatchEvent(event);
      };
      return { root, stores, controller, handles, sizes, pointer };
    }

    it("has one separator per boundary, labelled for assistive technology", () => {
      const { root, handles, controller } = setup();
      // Two panels side by side: one boundary, a vertical bar.
      expect(handles()).toHaveLength(1);
      expect(handles()[0]?.getAttribute("role")).toBe("separator");
      expect(handles()[0]?.getAttribute("aria-orientation")).toBe("vertical");
      expect(handles()[0]?.tabIndex).toBe(0);
      controller.destroy();
      root.remove();
      // Three panels need two boundaries, whatever way they are split.
      const three = setup(["a", "b", "c"]);
      expect(three.handles()).toHaveLength(2);
      three.controller.destroy();
      three.root.remove();
    });

    it("moves the boundary while dragging and saves the new sizes when released", () => {
      const { root, stores, controller, handles, sizes, pointer } = setup();
      const before = sizes();
      const handle = handles()[0] as HTMLElement;
      pointer(handle, "pointerdown", 333);
      pointer(handle, "pointermove", 433); // 100 px of 1000 = 10%
      const grown = root.querySelectorAll<HTMLElement>(".hilo-chat-cell");
      expect(Number.parseFloat((grown[0] as HTMLElement).style.flex)).toBeCloseTo(
        (before[0] as number) + 0.1,
      );
      // Nothing is stored (and nothing re-rendered) until the pointer is released.
      expect(sizes()).toEqual(before);
      pointer(handle, "pointerup", 433);
      expect(sizes()[0]).toBeCloseTo((before[0] as number) + 0.1);
      expect(sizes()[1]).toBeCloseTo((before[1] as number) - 0.1);
      expect(sizes().reduce((sum, size) => sum + size, 0)).toBeCloseTo(1);
      // A tab keeps its own sizes: the layout lives in the group, so it is also what is saved.
      expect(stores.navigation.getState().groups[0]?.layout).not.toBeNull();
      controller.destroy();
      root.remove();
    });

    it("never lets a panel shrink under the minimum size", () => {
      const { root, controller, handles, sizes, pointer } = setup();
      const handle = handles()[0] as HTMLElement;
      pointer(handle, "pointerdown", 333);
      pointer(handle, "pointermove", 5000); // far past the right edge
      pointer(handle, "pointerup", 5000);
      // b needs 220 px of 1000; c is untouched.
      expect(sizes()[1]).toBeGreaterThanOrEqual(0.22 - 1e-9);
      pointer(handle, "pointerdown", 600);
      pointer(handle, "pointermove", -4000);
      pointer(handle, "pointerup", -4000);
      expect(sizes()[0]).toBeGreaterThanOrEqual(0.22 - 1e-9);
      controller.destroy();
      root.remove();
    });

    it("moves with the arrow keys and resets the two neighbours with a double click", () => {
      const { root, controller, handles, sizes } = setup();
      const handle = handles()[0] as HTMLElement;
      const before = sizes();
      handle.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowRight", bubbles: true }));
      expect(sizes()[0]).toBeCloseTo((before[0] as number) + 0.02);
      handle.dispatchEvent(
        new KeyboardEvent("keydown", { key: "ArrowLeft", shiftKey: true, bubbles: true }),
      );
      expect(sizes()[0]).toBeCloseTo((before[0] as number) + 0.02 - 0.1);
      handle.dispatchEvent(new MouseEvent("dblclick", { bubbles: true }));
      const even = ((before[0] as number) + (before[1] as number)) / 2;
      expect(sizes()[0]).toBeCloseTo(even);
      expect(sizes()[1]).toBeCloseTo(even);
      controller.destroy();
      root.remove();
    });
  });

  describe("maximizing a panel", () => {
    function setup(ids: readonly string[] = ["a", "b", "c"]) {
      const root = document.createElement("div");
      document.body.appendChild(root);
      const stores = createCockpitStoreBundle({
        initialChats: ids.map((chatId) => ({
          kind: "agent" as const,
          chatId,
          title: chatId.toUpperCase(),
          modelName: "Codex",
          validationState: "UnchangedBlue" as const,
        })),
      });
      const editorView = new HiloEditorView({
        initialDocumentId: "src/main.ts",
        initialContent: "const ready = true;",
        ipcChannel: new InMemoryBinaryHostBridge(),
      });
      const controller = new CockpitDomController({ rootContainer: root, stores, editorView });
      const shown = () =>
        Array.from(root.querySelectorAll<HTMLElement>(".hilo-zone-3-grid .hilo-chat-cell"))
          .map((cell) => cell.dataset.chatId)
          .sort();
      const button = (chatId: string) =>
        root.querySelector<HTMLButtonElement>(
          `.hilo-chat-cell[data-chat-id="${chatId}"] .hilo-maximize-panel`,
        );
      const tab = (chatId: string) =>
        root.querySelector<HTMLElement>(
          `.hilo-zone-3-header .hilo-header-tab[data-chat-id="${chatId}"]`,
        );
      return { root, stores, controller, shown, button, tab };
    }

    it("shows only that panel when maximized, and every panel again when restored", () => {
      const { root, controller, shown, button } = setup();
      expect(shown()).toEqual(["a", "b", "c"]);
      expect(button("b")?.getAttribute("aria-label")).toBe("Maximize panel");
      button("b")?.click();
      expect(shown()).toEqual(["b"]);
      // The separators have nothing to separate while one panel fills the tab.
      expect(root.querySelector(".hilo-layout-handle")).toBeNull();
      expect(button("b")?.getAttribute("aria-label")).toBe("Restore panels");
      button("b")?.click();
      expect(shown()).toEqual(["a", "b", "c"]);
      expect(root.querySelectorAll(".hilo-layout-handle").length).toBeGreaterThan(0);
      controller.destroy();
      root.remove();
    });

    it("also toggles with a double click on the panel header, but not on its buttons", () => {
      const { root, controller, shown } = setup();
      const header = root.querySelector<HTMLElement>(
        '.hilo-chat-cell[data-chat-id="c"] .hilo-chat-cell-header',
      ) as HTMLElement;
      header.dispatchEvent(new MouseEvent("dblclick", { bubbles: true }));
      expect(shown()).toEqual(["c"]);
      header.dispatchEvent(new MouseEvent("dblclick", { bubbles: true }));
      expect(shown()).toHaveLength(3);
      // A double click on a button (it would double-trigger the action) is not a header gesture.
      const close = root.querySelector<HTMLElement>(
        '.hilo-chat-cell[data-chat-id="c"] .hilo-split-right',
      ) as HTMLElement;
      close.dispatchEvent(new MouseEvent("dblclick", { bubbles: true }));
      expect(shown()).toHaveLength(3);
      controller.destroy();
      root.remove();
    });

    it("uses the header tabs to switch the session shown alone", () => {
      const { root, controller, shown, button, tab } = setup();
      button("a")?.click();
      expect(shown()).toEqual(["a"]);
      tab("c")?.click();
      expect(shown()).toEqual(["c"]);
      expect(tab("c")?.getAttribute("aria-selected")).toBe("true");
      // All the sessions are still tabs; maximizing never hides them.
      expect(root.querySelectorAll(".hilo-zone-3-header .hilo-header-tab")).toHaveLength(3);
      controller.destroy();
      root.remove();
    });

    it("keeps each panel's content and scroll while it is hidden by another one", () => {
      const { root, stores, controller, button, shown } = setup();
      stores.sessionsStore.setState((prev) => ({
        ...prev,
        messagesByChatId: {
          ...prev.messagesByChatId,
          b: [
            {
              messageId: "m1",
              chatId: "b",
              role: "assistant",
              content: "keep me",
              renderedHtmlBlocks: ["keep me"],
              streaming: false,
            },
          ],
        },
      }));
      const cell = root.querySelector<HTMLElement>('.hilo-chat-cell[data-chat-id="b"]');
      button("a")?.click();
      expect(shown()).toEqual(["a"]);
      button("a")?.click();
      // The same element comes back (not a rebuilt one), with its content.
      expect(root.querySelector('.hilo-chat-cell[data-chat-id="b"]')).toBe(cell);
      expect(cell?.textContent).toContain("keep me");
      controller.destroy();
      root.remove();
    });

    it("hides the button when the tab has a single panel, and goes back when a panel is split", () => {
      const single = setup(["a"]);
      expect(single.button("a")?.hidden).toBe(true);
      single.controller.destroy();
      single.root.remove();

      const { root, stores, controller, shown, button } = setup(["a", "b"]);
      button("a")?.click();
      stores.createChat({ from: "a", direction: "row" });
      expect(shown()).toHaveLength(3);
      controller.destroy();
      root.remove();
    });
  });

  describe("aligning separators while dragging", () => {
    /** Two columns side by side, each split in two, with the horizontal bars 6px apart. */
    function setup() {
      const root = document.createElement("div");
      document.body.appendChild(root);
      const stores = createCockpitStoreBundle({
        initialChats: ["a", "b", "c", "d"].map((chatId) => ({
          kind: "agent" as const,
          chatId,
          title: chatId,
          modelName: "Codex",
          validationState: "UnchangedBlue" as const,
        })),
      });
      const editorView = new HiloEditorView({
        initialDocumentId: "src/main.ts",
        initialContent: "const ready = true;",
        ipcChannel: new InMemoryBinaryHostBridge(),
      });
      const controller = new CockpitDomController({ rootContainer: root, stores, editorView });
      const column = (ids: [string, string], top: number): LayoutNode => ({
        kind: "split",
        direction: "column",
        sizes: [top, 1 - top],
        children: ids.map((id) => ({ kind: "panel", id })),
      });
      const group = stores.navigation.getState().groups[0] as WorkGroup;
      stores.setWorkGroupLayout(group.id, {
        kind: "split",
        direction: "row",
        sizes: [0.5, 0.5],
        children: [column(["a", "b"], 0.5), column(["c", "d"], 0.51)],
      });
      for (const split of root.querySelectorAll<HTMLElement>(".hilo-layout-split")) {
        split.getBoundingClientRect = () => ({ width: 1000, height: 600 }) as DOMRect;
      }
      // The horizontal bars sit at y = 300 and y = 306 (their centres).
      const bars = Array.from(
        root.querySelectorAll<HTMLElement>('.hilo-layout-handle[aria-orientation="horizontal"]'),
      );
      [300, 306].forEach((center, index) => {
        (bars[index] as HTMLElement).getBoundingClientRect = () =>
          ({ top: center - 4.5, height: 9, left: 0, width: 500 }) as DOMRect;
      });
      const secondColumn = () => {
        const layout = resolveGroupLayout(stores.navigation.getState().groups[0] as WorkGroup);
        const child = layout?.kind === "split" ? layout.children[1] : null;
        return child?.kind === "split" ? child.sizes : [];
      };
      const drag = (to: number, init: MouseEventInit = {}) => {
        const bar = bars[1] as HTMLElement;
        const fire = (type: string, y: number) => {
          const event = new MouseEvent(type, { clientY: y, bubbles: true, ...init });
          Object.defineProperty(event, "pointerId", { value: 1 });
          bar.dispatchEvent(event);
        };
        fire("pointerdown", 306);
        fire("pointermove", to);
        const snapped = bar.dataset.snapped;
        fire("pointerup", to);
        return snapped;
      };
      return { root, controller, secondColumn, drag };
    }

    it("snaps a bar to another one that is a few pixels away, so the panels line up", () => {
      const { root, controller, secondColumn, drag } = setup();
      expect(drag(301)).toBe("true"); // 1px from the other bar (y = 300)
      expect(secondColumn()[0]).toBeCloseTo(0.5); // exactly the other column's split
      controller.destroy();
      root.remove();
    });

    it("does not snap when far from every other bar, or when Alt is held", () => {
      const far = setup();
      expect(far.drag(280)).toBe("false"); // 20px from y = 300
      expect(far.secondColumn()[0]).toBeCloseTo(0.51 - 26 / 600);
      far.controller.destroy();
      far.root.remove();

      const alt = setup();
      alt.drag(301, { altKey: true });
      expect(alt.secondColumn()[0]).toBeCloseTo(0.51 - 5 / 600);
      alt.controller.destroy();
      alt.root.remove();
    });
  });
});
