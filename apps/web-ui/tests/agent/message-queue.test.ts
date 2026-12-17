// @vitest-environment happy-dom
import { afterEach, expect, it, vi } from "vitest";
import { AgentMessageQueue } from "../../src/agent/message-queue.js";
import { AgentSessionConnection } from "../../src/agent/session-connection.js";
import { AgentStore } from "../../src/agent/store.js";
import { saveAgentPreferences } from "../../src/stores/preferences/agent-preferences.js";
import { ChatComposer } from "../../src/ui/chat-composer.js";

const cleanups: (() => void)[] = [];
afterEach(() => {
  for (const cleanup of cleanups.splice(0)) cleanup();
  saveAgentPreferences(document, { submitWithModEnter: false, newMessages: "Queue" });
});
function setup() {
  const store = new AgentStore(() => undefined);
  const composer = new ChatComposer(
    document,
    () => {},
    () => {},
  );
  const connection = new AgentSessionConnection(
    store,
    {
      start: async () => {
        throw new Error("unexpected connection");
      },
    },
    { agentId: "test", name: "Test" },
    undefined,
    {
      restoring: () => undefined,
      connecting: () => {},
      changed: () => {},
      terminalOutput: () => {},
      sent: () => {},
      run: () => {},
    },
  );
  const send = vi.fn((_text: string, delivered?: (accepted: boolean) => void) => delivered?.(true));
  const cancel = vi.fn();
  const queue = new AgentMessageQueue(
    composer,
    store,
    connection,
    () => {},
    () => {},
    send,
    cancel,
  );
  const unsubscribe = store.subscribe(() => queue.onTurnStateChanged());
  cleanups.push(() => {
    unsubscribe();
    queue.dispose();
    connection.dispose();
    composer.destroy();
    store.dispose();
  });
  return { store, composer, connection, send, cancel, queue };
}

it("merges busy messages and sends once after repeated idle notifications", async () => {
  const { composer, store, send } = setup();
  store.setState((s) => ({ ...s, busy: true }));
  composer.onBusySend?.("one");
  composer.onBusySend?.("two");
  store.setState((s) => ({ ...s, busy: false }));
  store.setState((s) => ({ ...s }));
  await Promise.resolve();
  expect(send).toHaveBeenCalledExactlyOnceWith("one\n\ntwo", expect.any(Function));
});
it("Interrupt cancels immediately and waits for idle before delivery", async () => {
  saveAgentPreferences(document, { submitWithModEnter: false, newMessages: "Interrupt" });
  const { composer, store, cancel, send } = setup();
  store.setState((s) => ({ ...s, busy: true }));
  composer.onBusySend?.("next");
  expect(cancel).toHaveBeenCalledOnce();
  expect(send).not.toHaveBeenCalled();
  store.setState((s) => ({ ...s, busy: false }));
  await Promise.resolve();
  expect(send).toHaveBeenCalledExactlyOnceWith("next", expect.any(Function));
});
it("restores an errored queue as draft and drops a scheduled flush on close", async () => {
  const { composer, store, queue, send } = setup();
  const restore = vi.spyOn(composer, "prependDraft");
  composer.onBusySend?.("recover");
  store.setState((s) => ({ ...s, error: "disconnected" }));
  await Promise.resolve();
  expect(restore).toHaveBeenCalledWith("recover");
  store.setState((s) => ({ ...s, error: "" }));
  composer.onBusySend?.("closed");
  queue.onTurnStateChanged();
  queue.dispose();
  await Promise.resolve();
  expect(send).not.toHaveBeenCalled();
  expect(queue.attachNote({ id: "closed", label: "", text: "", prompt: "" })).toBeNull();
});
it("keeps notes through pending connection, sends them in order and removes them once", () => {
  const { queue, connection, send, composer } = setup();
  const onSent = vi.fn();
  const onRemoved = vi.fn();
  queue.attachNote({ id: "a", label: "A", text: "a", prompt: "note A", onSent });
  queue.attachNote({ id: "b", label: "B", text: "b", prompt: "note B", onRemoved });
  connection.pendingPrompt = "waiting";
  queue.submitWithNotes("message");
  expect(send).not.toHaveBeenCalled();
  expect(onSent).not.toHaveBeenCalled();
  composer.onAttachmentRemoved?.("b");
  expect(onRemoved).toHaveBeenCalledOnce();
  queue.attachNote({ id: "c", label: "C", text: "c", prompt: "note C" });
  connection.pendingPrompt = null;
  queue.submitWithNotes("message");
  expect(send).toHaveBeenCalledExactlyOnceWith("note A\n\nnote C\n\nmessage", expect.any(Function));
  expect(onSent).toHaveBeenCalledOnce();
  queue.submitWithNotes("next");
  expect(send).toHaveBeenLastCalledWith("next", expect.any(Function));
  expect(onSent).toHaveBeenCalledOnce();
});

it("does not remove a replacement note through an old detach callback", () => {
  const { queue, composer } = setup();
  const detach = queue.attachNote({ id: "n", label: "Old", text: "old", prompt: "old" });
  queue.attachNote({ id: "n", label: "New", text: "replacement", prompt: "replacement" });
  detach?.();
  expect(composer.element.textContent).toContain("replacement");
});

it("keeps a failed queued delivery and preserves a newer draft when restoring it", async () => {
  const { queue, composer, store, send } = setup();
  let delivered: ((accepted: boolean) => void) | undefined;
  send.mockImplementationOnce((_text, callback) => {
    delivered = callback;
  });
  composer.onBusySend?.("queued text");
  queue.onTurnStateChanged();
  await Promise.resolve();
  expect(composer.element.textContent).toContain("queued text");
  composer.restoreDraft("new draft");
  delivered?.(false);
  store.setState((s) => ({ ...s, busy: false, error: "offline" }));
  await Promise.resolve();
  expect(composer.draftText).toBe("queued text\n\nnew draft");
  expect(send).toHaveBeenCalledOnce();
});

it("retains a failed message separately when a newer draft was typed", () => {
  const { queue, composer, send } = setup();
  let delivered: ((accepted: boolean) => void) | undefined;
  send.mockImplementationOnce((_text, callback) => {
    delivered = callback;
  });
  composer.restoreDraft("original");
  queue.submitWithNotes("original");
  composer.restoreDraft("new draft");
  delivered?.(false);
  expect(composer.draftText).toBe("new draft");
  expect(composer.element.textContent).toContain("Not sent");
  expect(composer.element.textContent).toContain("original");
  const restore = [...composer.element.querySelectorAll("button")].find(
    (button) => button.textContent === "Restore draft",
  );
  restore?.click();
  expect(composer.draftText).toBe("original\n\nnew draft");
  expect(composer.element.textContent).not.toContain("Not sent");
});

it("preserves a draft edited away and back to the same submitted text", () => {
  const { queue, composer, send } = setup();
  let delivered: ((accepted: boolean) => void) | undefined;
  send.mockImplementationOnce((_text, callback) => {
    delivered = callback;
  });
  composer.restoreDraft("same text");
  queue.submitWithNotes("same text");
  composer.restoreDraft("changed");
  composer.restoreDraft("same text");
  delivered?.(true);
  expect(composer.draftText).toBe("same text");
});
