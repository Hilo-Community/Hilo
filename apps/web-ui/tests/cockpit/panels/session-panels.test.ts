import { promptInputOf } from "@hilo/editor-cm6";
// @vitest-environment happy-dom
import { expect, it, vi } from "vitest";
import { SessionPanels } from "../../../src/cockpit/panels/session-panels.js";
import { createCockpitStoreBundle } from "../../../src/stores/index.js";

it("retains ACP ownership across hiding and group switches, disposes on closure and preserves history on teardown", () => {
  const stores = createCockpitStoreBundle();
  const remove = vi.fn(async () => {});
  const host = {
    start: vi.fn(),
    transcripts: { remove, load: vi.fn(async () => null), save: vi.fn(async () => {}) },
  };
  stores.createChat({ kind: "agent", agentId: "codex", title: "Codex", modelName: "Codex" });
  const chat = stores.sessionsStore
    .getState()
    .chats.find((c) => c.kind === "agent" && c.agentId === "codex");
  if (!chat) throw new Error("missing agent");
  const owners = new SessionPanels(
    document,
    stores,
    null,
    { host, openLocation: async () => {} },
    undefined,
    undefined,
    () => {},
  );
  const pane = owners.ensureAgent(chat);
  const destroy = vi.spyOn(pane, "destroy");
  const discard = vi.spyOn(pane, "discard");
  stores.hideChatPanel(chat.chatId);
  stores.createWorkGroup("other");
  owners.reconcile(stores.sessionsStore.getState().chats);
  expect(owners.ensureAgent(chat)).toBe(pane);
  expect(destroy).not.toHaveBeenCalled();
  // Permanent removal is distinct from hiding a panel.
  owners.reconcile(stores.sessionsStore.getState().chats.filter((c) => c.chatId !== chat.chatId));
  expect(discard).toHaveBeenCalledOnce();
  expect(destroy).toHaveBeenCalledOnce();
  expect(owners.agentsById.has(chat.chatId)).toBe(false);
  const next = owners.ensureAgent(chat);
  const nextDiscard = vi.spyOn(next, "discard");
  owners.destroy();
  expect(nextDiscard).not.toHaveBeenCalled();
  expect(owners.agentsById.size).toBe(0);
});

it("keeps a terminal instance across groups and releases it only when removed", () => {
  const stores = createCockpitStoreBundle();
  stores.createChat({ kind: "terminal" });
  const chat = stores.sessionsStore.getState().chats.find((c) => c.kind === "terminal");
  if (!chat) throw new Error("missing terminal");
  const host = { open: vi.fn() };
  const createView = vi.fn();
  const owners = new SessionPanels(
    document,
    stores,
    { host, createView },
    null,
    undefined,
    undefined,
    () => {},
  );
  const pane = owners.ensureTerminal(chat);
  if (!pane) throw new Error("missing pane");
  const destroy = vi.spyOn(pane, "destroy");
  stores.createWorkGroup("other");
  owners.reconcile(stores.sessionsStore.getState().chats);
  expect(owners.ensureTerminal(chat)).toBe(pane);
  expect(destroy).not.toHaveBeenCalled();
  expect(host.open).not.toHaveBeenCalled();
  owners.reconcile([]);
  expect(destroy).toHaveBeenCalledOnce();
  owners.destroy();
  expect(destroy).toHaveBeenCalledOnce();
});

it("owns exactly one native composer per session and releases its status subscription", () => {
  const stores = createCockpitStoreBundle();
  const unsubscribe = vi.fn();
  const host = { send: vi.fn(), cancel: vi.fn(), onStatusChanged: vi.fn(() => unsubscribe) };
  const owners = new SessionPanels(document, stores, null, null, host, undefined, () => {});
  const id = stores.sessionsStore.getState().activeChatId;
  const pane = owners.ensureNative(id);
  const again = owners.ensureNative(id);
  // Clean both up even if the old implementation created a duplicate editor.
  try {
    expect(again).toBe(pane);
  } finally {
    if (again !== pane) pane.destroy();
    owners.destroy();
  }
  expect(unsubscribe).toHaveBeenCalledOnce();
});

it("retains a native draft and request across hiding and groups, cancels only on permanent closure", async () => {
  const stores = createCockpitStoreBundle();
  let resolve!: (reply: string) => void;
  const response = new Promise<string>((done) => {
    resolve = done;
  });
  const host = { send: vi.fn(() => response), cancel: vi.fn(async () => {}) };
  const owners = new SessionPanels(document, stores, null, null, host, undefined, () => {});
  const id = stores.sessionsStore.getState().activeChatId;
  const pane = owners.ensureNative(id);
  const destroy = vi.spyOn(pane, "destroy");
  const editor = pane.wrapper.querySelector(".cm-editor");
  const input = promptInputOf(editor);
  if (!input) throw new Error("missing native composer");
  try {
    input.setText("hello");
    pane.wrapper.querySelector("form")?.dispatchEvent(new Event("submit", { cancelable: true }));
    expect(host.send).toHaveBeenCalledOnce();
    const requestId = pane.requestId;
    input.setText("next draft");
    stores.hideChatPanel(id);
    stores.createWorkGroup("other");
    owners.reconcile(stores.sessionsStore.getState().chats);
    expect(owners.ensureNative(id)).toBe(pane);
    expect(pane.wrapper.querySelector(".cm-editor")).toBe(editor);
    expect(input.getText()).toBe("next draft");
    expect(pane.requestId).toBe(requestId);
    expect(destroy).not.toHaveBeenCalled();
    expect(host.cancel).not.toHaveBeenCalled();

    stores.closeChat(id);
    owners.reconcile(stores.sessionsStore.getState().chats);
    expect(destroy).toHaveBeenCalledOnce();
    expect(host.cancel).toHaveBeenCalledExactlyOnceWith(requestId);
    expect(owners.nativeById.has(id)).toBe(false);
    const messagesAfterClose = stores.sessionsStore.getState().messagesByChatId[id];
    resolve("late reply");
    await response;
    expect(stores.sessionsStore.getState().messagesByChatId[id]).toBe(messagesAfterClose);
    expect(stores.sessionsStore.getState().chats.some((chat) => chat.chatId === id)).toBe(false);
  } finally {
    owners.destroy();
  }
  expect(destroy).toHaveBeenCalledOnce();
});

it("destroys every native pane on workspace teardown and unsubscribes once", () => {
  const stores = createCockpitStoreBundle();
  const unsubscribe = vi.fn();
  const host = { send: vi.fn(), cancel: vi.fn(), onStatusChanged: vi.fn(() => unsubscribe) };
  const owners = new SessionPanels(document, stores, null, null, host, undefined, () => {});
  const first = owners.ensureNative(stores.sessionsStore.getState().activeChatId);
  stores.createChat();
  const second = owners.ensureNative(stores.sessionsStore.getState().activeChatId);
  const firstDestroy = vi.spyOn(first, "destroy");
  const secondDestroy = vi.spyOn(second, "destroy");
  owners.destroy();
  expect(firstDestroy).toHaveBeenCalledOnce();
  expect(secondDestroy).toHaveBeenCalledOnce();
  expect(owners.nativeById.size).toBe(0);
  expect(unsubscribe).toHaveBeenCalledOnce();
});
