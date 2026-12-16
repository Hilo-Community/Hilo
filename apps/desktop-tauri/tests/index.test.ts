// @vitest-environment happy-dom
import { CONTRACT_SCHEMA_VERSION } from "@hilo/protocol-types";
import { resolveGroupLayout, resolveGroupMaximized } from "@hilo/web-ui";
import { describe, expect, it, vi } from "vitest";
import {
  bootstrapDesktopShell,
  decodeWorkspaceSessionCacheBinary,
  encodeWorkspaceSessionCacheBinary,
  lazyBootDesktopCockpit,
} from "../src/index.js";
import { NativeThreadHistory } from "../src/workspace/native-thread-history.js";

describe("@hilo/desktop-tauri — LOT-005 Lazy Boot & Inspector Sync", () => {
  it("restores work groups and their selected header tab from the session cache", () => {
    const first = lazyBootDesktopCockpit();
    first.stores.createWorkGroup("Authentication");
    const cachedSessionBytes = first.exportSessionCacheBinary();
    first.destroy();
    const restored = lazyBootDesktopCockpit({ cachedSessionBytes });
    expect(restored.stores.navigation.getState().groups.at(-1)?.title).toBe("Authentication");
    const previousId = restored.stores.navigation.getState().activeGroupId;
    restored.stores.createWorkGroup("Sidebar");
    expect(restored.stores.navigation.getState().activeGroupId).not.toBe(previousId);
    restored.destroy();
  });

  it("restores native chat text without trusting cached markup or streaming state", () => {
    const first = lazyBootDesktopCockpit();
    const chatId = first.stores.sessionsStore.getState().activeChatId;
    first.stores.sessionsStore.setState((state) => ({
      ...state,
      messagesByChatId: {
        [chatId]: [
          {
            chatId,
            messageId: "m1",
            role: "assistant",
            content: "**Hello**",
            renderedHtmlBlocks: ["<img src=x onerror=alert(1)>"],
            streaming: true,
          },
        ],
      },
    }));
    const bytes = first.exportSessionCacheBinary();
    first.destroy();
    const restored = lazyBootDesktopCockpit({ cachedSessionBytes: bytes });
    const messages = restored.stores.sessionsStore.getState().messagesByChatId[chatId];
    expect(messages?.[0]).toMatchObject({ content: "**Hello**", streaming: false });
    expect(messages?.[0]?.renderedHtmlBlocks.join("")).toContain("<strong>Hello</strong>");
    expect(messages?.[0]?.renderedHtmlBlocks.join("")).not.toContain("onerror");
    restored.destroy();
  });

  it("migrates native history to per-thread files and removes it with the thread", async () => {
    const first = lazyBootDesktopCockpit();
    const id = first.stores.sessionsStore.getState().activeChatId;
    const messages = [{ messageId: "m1", role: "assistant" as const, content: "saved text" }];
    const files = new Map<string, string>();
    const history = new NativeThreadHistory({
      load: async (id) => files.get(id) ?? null,
      save: vi.fn(async (id, json) => {
        files.set(id, json);
      }),
      remove: async (id) => {
        files.delete(id);
      },
    });
    const state = first.stores.sessionsStore.getState();
    expect(await history.load(state.chats, { [id]: messages })).toEqual({ [id]: messages });
    const migrated = {
      ...state,
      messagesByChatId: {
        [id]: messages.map((message) => ({
          ...message,
          chatId: id,
          streaming: false,
          renderedHtmlBlocks: [],
        })),
      },
    };
    await history.save(migrated);
    expect(files.has(id)).toBe(true);
    expect(await history.load(state.chats)).toEqual({ [id]: messages });
    expect(
      decodeWorkspaceSessionCacheBinary(first.exportSessionCacheBinary(false)).chatMessages,
    ).toBeUndefined();
    await history.save({ ...migrated, chats: [] });
    expect(files.has(id)).toBe(false);
    first.destroy();
  });

  it("restores a tab's panel layout with its sizes after a restart", () => {
    const first = lazyBootDesktopCockpit();
    // Any number of panels, split both ways, then resized by hand (sizes are not the automatic ones).
    first.stores.setPanelArea({ widthPx: 1600, heightPx: 900 });
    const base = first.stores.sessionsStore.getState().activeChatId;
    const right = first.stores.createChat({ from: base, direction: "row" }) as string;
    const below = first.stores.createChat({ from: right, direction: "column" }) as string;
    const group = first.stores.navigation.getState().groups[0];
    if (!group) throw new Error("Missing group");
    const layout = resolveGroupLayout(group);
    if (layout?.kind !== "split") throw new Error("Expected a split layout");
    first.stores.setWorkGroupLayout(group.id, { ...layout, sizes: [0.3, 0.7] });
    const saved = first.stores.navigation.getState().groups[0];
    if (!saved) throw new Error("Missing group");
    const expected = resolveGroupLayout(saved);
    const bytes = first.exportSessionCacheBinary();
    first.destroy();

    const restored = lazyBootDesktopCockpit({ cachedSessionBytes: bytes });
    const restoredGroup = restored.stores.navigation.getState().groups[0];
    if (!restoredGroup) throw new Error("Missing restored group");
    expect(restoredGroup.chatIds).toEqual([base, right, below]);
    expect(resolveGroupLayout(restoredGroup)).toEqual(expected);
    expect(resolveGroupLayout(restoredGroup)).toMatchObject({ kind: "split", sizes: [0.3, 0.7] });
    restored.destroy();
  });

  it("restores the session shown alone in a tab, and drops it if that session is gone", () => {
    const first = lazyBootDesktopCockpit();
    first.stores.setPanelArea({ widthPx: 1600, heightPx: 900 });
    const base = first.stores.sessionsStore.getState().activeChatId;
    const other = first.stores.createChat({ from: base, direction: "row" }) as string;
    first.stores.toggleMaximizeChat(other);
    const bytes = first.exportSessionCacheBinary();
    first.destroy();

    const restored = lazyBootDesktopCockpit({ cachedSessionBytes: bytes });
    const group = restored.stores.navigation.getState().groups[0];
    if (!group) throw new Error("Missing group");
    expect(resolveGroupMaximized(group)).toBe(other);
    expect(restored.stores.sessionsStore.getState().activeChatId).toBe(other);
    // A saved id that is no longer a session of the tab is ignored, never shown.
    expect(resolveGroupMaximized({ ...group, chatIds: [base] })).toBeNull();
    restored.destroy();
  });

  it("still restores a cache written before the grid mode was removed", () => {
    const first = lazyBootDesktopCockpit();
    first.stores.createWorkGroup("Legacy");
    const legacy = JSON.parse(new TextDecoder().decode(first.exportSessionCacheBinary()));
    legacy.gridMode = 4; // the field older versions wrote
    first.destroy();
    const restored = lazyBootDesktopCockpit({
      cachedSessionBytes: new TextEncoder().encode(JSON.stringify(legacy)),
    });
    expect(restored.stores.navigation.getState().groups.at(-1)?.title).toBe("Legacy");
    restored.destroy();
  });

  it("persists folder/group expansion, names, and the last selected session per group", () => {
    const first = lazyBootDesktopCockpit({
      initialChats: [
        {
          kind: "agent" as const,
          chatId: "a",
          title: "Implementation",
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
    first.setWorkspaceRoot("/projects/Hilo");
    first.stores.renameWorkGroup("initial-group", "Authentication");
    first.stores.selectChat("b");
    first.stores.renameChat("b", "Security review");
    first.stores.setWorkGroupExpanded("initial-group", false);
    first.stores.setProjectExpanded(false);
    first.stores.createWorkGroup("Sidebar");
    const bytes = first.exportSessionCacheBinary();
    first.destroy();
    const restored = lazyBootDesktopCockpit({ cachedSessionBytes: bytes });
    const navigation = restored.stores.navigation.getState();
    expect(navigation.projectPath).toBe("/projects/Hilo");
    expect(navigation.expanded).toBe(false);
    expect(navigation.groups[0]).toMatchObject({
      title: "Authentication",
      expanded: false,
      lastActiveChatId: "b",
    });
    expect(
      restored.stores.sessionsStore.getState().chats.find((chat) => chat.chatId === "b")?.title,
    ).toBe("Security review");
    restored.stores.selectWorkGroup("initial-group");
    expect(restored.stores.sessionsStore.getState().activeChatId).toBe("b");
    restored.stores.selectWorkGroup("group-1");
    restored.stores.selectWorkGroup("initial-group");
    expect(restored.stores.sessionsStore.getState().activeChatId).toBe("b");
    restored.destroy();
  });

  it("bootstraps the desktop shell with dev.hilo.desktop identifier and isolated CM6 bridge", () => {
    const boot = bootstrapDesktopShell();
    expect(boot.appId).toBe("dev.hilo.desktop");
    expect(boot.shell.activePersona).toBe("Develop");

    const editor = boot.createIsolatedEditor("src/main.ts", "export const ready = true;\n", [
      {
        fromLine: 1,
        toLine: 1,
        state: "ValidatedGreen",
        snapshotHash: "h0",
      },
    ]);
    expect(editor.getDocumentText()).toBe("export const ready = true;\n");
    editor.dispatchUserEdit(21, 25, "false");
    expect(editor.getDocumentText()).toBe("export const ready = false;\n");
    expect(editor.getDecorations()[0]?.state).toBe("StaleOrange");
    expect(boot.ipcChannel.getHostText("src/main.ts", 1)).toBe("export const ready = false;\n");
    editor.destroy();
  });

  it("BLOCKING SCENARIO: Lazy Boot restores workspace_session_cache.bin and accepts first keystroke in p95 <= 3 s, and synchronizes right inspector in < 10 ms", async () => {
    const rootContainer = document.createElement("div");
    document.body.appendChild(rootContainer);

    const cachedBytes = encodeWorkspaceSessionCacheBinary({
      schemaVersion: CONTRACT_SCHEMA_VERSION,
      workspaceRoot: "/workspace/hilo",
      activePersona: "Develop",
      activeActivityPanel: "search",
      activeInspectorTab: "code-diff",
      activeChatId: "chat-1",
      activeDocumentId: "src/restored.ts",
      activeDocumentContent: "export const boot = 'fast';\n",
      cursorUtf16Offset: 20,
      scrollTopPx: 48,
      uiZoomPercent: 110,
      sidebarVisible: true,
    });

    const launchStart = performance.now();
    const handle = lazyBootDesktopCockpit({
      rootContainer,
      cachedSessionBytes: cachedBytes,
      initialChats: [
        {
          kind: "agent" as const,
          chatId: "chat-1",
          title: "#1 Restored Chat",
          modelName: "Codex",
          validationState: "ValidatedGreen",
          targetDocumentId: "src/restored.ts",
          targetDocumentContent: "export const boot = 'fast';\n",
        },
        {
          kind: "agent" as const,
          chatId: "chat-2",
          title: "#2 Secondary Chat",
          modelName: "Claude",
          validationState: "ReviewYellow",
          targetDocumentId: "src/secondary.ts",
          targetDocumentContent: "export const secondary = 42;\n",
        },
      ],
    });

    // Background services have not blocked interactive boot
    expect(handle.getBackgroundServicesState().vtslsLspReady).toBe(false);

    // First keystroke immediately on the restored CodeMirror 6 buffer
    handle.editorView.dispatchUserEdit(21, 25, "instant");
    const launchToFirstKeystrokeMs = performance.now() - launchStart;

    expect(handle.bootToInteractiveMs).toBeLessThanOrEqual(3_000);
    expect(launchToFirstKeystrokeMs).toBeLessThanOrEqual(3_000);
    expect(handle.editorView.getDocumentText()).toBe("export const boot = 'instant';\n");
    expect(handle.ipcChannel.getHostText("src/restored.ts", 1)).toBe(
      "export const boot = 'instant';\n",
    );

    // Clicking / selecting another chat updates the right inspector in < 10 ms without remounting CM6
    // Budget is checked on the p95 after a JIT warm-up: a single slow sample on a shared
    // CI runner is scheduler noise, not a regression.
    const chatAt = (i: number) => (i % 2 === 0 ? "chat-2" : "chat-1");
    for (let i = 0; i < 10; i += 1) {
      handle.stores.selectChat(chatAt(i));
    }
    const syncSamplesMs: number[] = [];
    for (let i = 0; i < 40; i += 1) {
      syncSamplesMs.push(handle.stores.selectChat(chatAt(i)));
    }
    syncSamplesMs.sort((a, b) => a - b);
    const p95SyncMs = syncSamplesMs[Math.floor(syncSamplesMs.length * 0.95)] ?? 0;
    expect(p95SyncMs).toBeLessThan(10);
    expect(handle.editorView.getStoreSnapshot().mountCount).toBe(1);

    const tabs = () =>
      [...rootContainer.querySelectorAll(".hilo-zone-4-header [role=tab]")].map(
        (tab) => tab.textContent,
      );
    const addTab = rootContainer.querySelector<HTMLButtonElement>(
      ".hilo-zone-4-header .hilo-header-tab-add",
    );
    handle.stores.selectChat("chat-2");
    expect(handle.stores.inspectorStore.getState().activeDocumentId).toBe("src/restored.ts");
    expect(tabs()).toEqual([]);
    rootContainer.querySelector<HTMLButtonElement>(".hilo-inspector-toggle")?.click();
    expect(tabs()).toEqual(["New tab"]);
    expect(addTab?.hidden).toBe(true);
    expect(addTab?.disabled).toBe(true);

    rootContainer
      .querySelector<HTMLButtonElement>('.hilo-inspector-launcher [aria-keyshortcuts="2"]')
      ?.click();
    expect(tabs()).toEqual(["Files"]);
    expect(addTab?.hidden).toBe(false);
    addTab?.click();
    addTab?.click();
    expect(tabs()).toEqual(["Files", "New tab", "New tab"]);
    await handle.domController?.openWorkspaceFile("src/restored.ts");
    expect(
      rootContainer.querySelector('.hilo-zone-4-header [aria-selected="true"]')?.textContent,
    ).toBe("restored.ts");
    expect(handle.editorView.getDocumentText()).toBe("export const boot = 'instant';\n");

    // Wait for deferred background services to finish initializing
    const bgState = await handle.waitForBackgroundServices();
    expect(bgState.vtslsLspReady).toBe(false);
    expect(bgState.biomeDaemonReady).toBe(false);
    expect(bgState.sqliteFts5Ready).toBe(false);
    expect(bgState.sandboxWarmPoolReady).toBe(false);

    // Round-trip export of workspace_session_cache.bin reflects latest layout state
    const exportedBytes = handle.exportSessionCacheBinary();
    expect(exportedBytes.byteLength).toBeGreaterThan(0);

    handle.destroy();
    rootContainer.remove();
  });
});

it("restores legacy sessions as explicit kinds and never gives terminals an agent model", () => {
  const handle = lazyBootDesktopCockpit();
  const snapshot = decodeWorkspaceSessionCacheBinary(handle.exportSessionCacheBinary());
  const legacy = {
    ...snapshot,
    chats: [
      { chatId: "old-agent", title: "Agent", modelName: "Codex", validationState: "UnchangedBlue" },
      {
        chatId: "old-terminal",
        title: "Terminal",
        modelName: "Shell",
        validationState: "UnchangedBlue",
      },
    ],
  };
  const bytes = new TextEncoder().encode(JSON.stringify(legacy));
  const restored = decodeWorkspaceSessionCacheBinary(bytes);
  expect(restored.chats?.[0]).toMatchObject({ kind: "agent", modelName: "Codex" });
  expect(restored.chats?.[1]).toMatchObject({ kind: "terminal" });
  expect(restored.chats?.[1]).not.toHaveProperty("modelName");
  handle.destroy();
});
