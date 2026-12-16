import { describe, expect, it, vi } from "vitest";
import { AgentSessionConnection } from "../../src/agent/session-connection.js";
import {
  type AcpEvent,
  type AgentHandle,
  type AgentHost,
  AgentStore,
} from "../../src/agent/store.js";

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((done) => {
    resolve = done;
  });
  return { promise, resolve };
}
const settle = async () => {
  for (let i = 0; i < 10; i++) await Promise.resolve();
};
function setup() {
  const store = new AgentStore(() => undefined);
  const handles: AgentHandle[] = [];
  const receivers: ((event: AcpEvent) => void)[] = [];
  const actions: (() => Promise<void> | undefined)[] = [];
  const host: AgentHost = {
    start: vi.fn(async (_config, onEvent) => {
      receivers.push(onEvent);
      const handle: AgentHandle = {
        prompt: vi.fn(async () => undefined),
        stop: vi.fn(async () => undefined),
        cancel: vi.fn(async () => undefined),
        answer: vi.fn(async () => undefined),
      };
      handles.push(handle);
      return handle;
    }),
  };
  const sent = vi.fn();
  const changed = vi.fn();
  const connection = new AgentSessionConnection(
    store,
    host,
    { agentId: "codex", name: "Codex" },
    undefined,
    {
      restoring: () => undefined,
      connecting: () => undefined,
      changed,
      terminalOutput: () => undefined,
      sent,
      run: (action) => actions.push(action),
    },
  );
  store.subscribe(() => connection.sendPending());
  return { store, host, connection, handles, receivers, actions, sent, changed };
}

describe("ACP connection delivery", () => {
  it("delivers a pre-ready message once, even when readiness precedes the returned handle", async () => {
    const s = setup();
    const started = deferred<AgentHandle>();
    const handle: AgentHandle = {
      prompt: vi.fn(async () => undefined),
      stop: vi.fn(async () => undefined),
      cancel: vi.fn(async () => undefined),
      answer: vi.fn(async () => undefined),
    };
    vi.mocked(s.host.start).mockImplementation(async (_config, receive) => {
      receive({ type: "ready", sessionId: "s" });
      s.store.flush();
      return started.promise;
    });
    s.connection.submit("hello");
    await settle();
    expect(s.actions).toHaveLength(0);
    started.resolve(handle);
    await settle();
    s.connection.sendPending();
    s.store.setState((state) => ({ ...state }));
    expect(s.actions).toHaveLength(1);
    await s.actions[0]?.();
    expect(handle.prompt).toHaveBeenCalledExactlyOnceWith("hello");
    s.connection.dispose();
    s.store.dispose();
  });

  it("ignores late events from a replaced connection", async () => {
    const s = setup();
    await s.connection.begin();
    const oldReceive = s.receivers[0];
    await s.connection.begin();
    oldReceive?.({ type: "error", reason: "obsolete error" });
    s.receivers[1]?.({ type: "ready", sessionId: "current" });
    s.store.flush();
    expect(s.store.getState()).toMatchObject({ error: "", sessionId: "current", ready: true });
    expect(s.handles[0]?.stop).toHaveBeenCalledOnce();
    s.connection.dispose();
    s.store.dispose();
  });

  it("stops a handle returned after disposal without notifying the view", async () => {
    const s = setup();
    const started = deferred<AgentHandle>();
    const handle: AgentHandle = {
      prompt: vi.fn(async () => undefined),
      stop: vi.fn(async () => undefined),
      cancel: vi.fn(async () => undefined),
      answer: vi.fn(async () => undefined),
    };
    vi.mocked(s.host.start).mockReturnValue(started.promise);
    const begin = s.connection.begin();
    await settle();
    s.connection.dispose();
    const notifications = s.changed.mock.calls.length;
    started.resolve(handle);
    await begin;
    expect(handle.stop).toHaveBeenCalledOnce();
    expect(s.changed).toHaveBeenCalledTimes(notifications);
    s.store.dispose();
  });

  it("does not surface a rejected prompt from an obsolete generation", async () => {
    const s = setup();
    await s.connection.begin();
    s.receivers[0]?.({ type: "ready", sessionId: "old" });
    s.store.flush();
    let reject!: (error: Error) => void;
    const reply = new Promise<void>((_resolve, fail) => {
      reject = fail;
    });
    const handle = s.handles[0];
    if (!handle) throw new Error("Missing handle");
    vi.mocked(handle.prompt).mockReturnValueOnce(reply);
    s.connection.submit("old prompt");
    const delivery = s.actions[0]?.();
    await settle();
    await s.connection.begin();
    s.receivers[1]?.({ type: "ready", sessionId: "current" });
    s.store.flush();
    reject(new Error("old prompt rejected"));
    await expect(delivery).resolves.toBeUndefined();
    expect(s.sent).not.toHaveBeenCalled();
    expect(s.store.getState()).toMatchObject({ error: "", sessionId: "current" });
    s.connection.dispose();
    s.store.dispose();
  });

  it("does not run a deferred prompt or reconnect after disposal", async () => {
    const s = setup();
    await s.connection.begin();
    s.receivers[0]?.({ type: "ready", sessionId: "s" });
    s.store.flush();
    s.connection.submit("must not leave after close");
    expect(s.actions).toHaveLength(1);
    s.connection.dispose();
    await s.actions[0]?.();
    s.connection.activate();
    await settle();
    expect(s.handles[0]?.prompt).not.toHaveBeenCalled();
    expect(s.host.start).toHaveBeenCalledOnce();
    s.store.dispose();
  });
  it.each(["reconnect", "close"])("does not execute a deferred Stop after %s", async (action) => {
    const s = setup();
    await s.connection.begin();
    s.connection.cancel();
    expect(s.actions).toHaveLength(1);
    if (action === "reconnect") await s.connection.begin();
    else s.connection.dispose();
    await s.actions[0]?.();
    for (const handle of s.handles) expect(handle.cancel).not.toHaveBeenCalled();
    s.connection.dispose();
    s.store.dispose();
  });

  it("reports Stop errors from the current session", async () => {
    const s = setup();
    await s.connection.begin();
    const handle = s.handles[0];
    if (!handle) throw new Error("Missing handle");
    vi.mocked(handle.cancel).mockRejectedValueOnce(new Error("current cancellation failed"));
    s.connection.cancel();
    await expect(s.actions[0]?.()).rejects.toThrow("current cancellation failed");
    s.connection.dispose();
    s.store.dispose();
  });

  it("cancels the current handle without stopping or reconnecting it", async () => {
    const s = setup();
    await s.connection.begin();
    s.connection.cancel();
    expect(s.handles[0]?.cancel).not.toHaveBeenCalled();
    await s.actions[0]?.();
    expect(s.handles[0]?.cancel).toHaveBeenCalledOnce();
    expect(s.handles[0]?.stop).not.toHaveBeenCalled();
    expect(s.host.start).toHaveBeenCalledOnce();
    s.connection.dispose();
    s.store.dispose();
  });

  it("ignores Stop while reconnect is still stopping the previous handle", async () => {
    const s = setup();
    await s.connection.begin();
    s.receivers[0]?.({ type: "ready", sessionId: "old" });
    s.store.flush();
    const old = s.handles[0];
    if (!old) throw new Error("Missing handle");
    const stopped = deferred<void>();
    vi.mocked(old.stop).mockReturnValueOnce(stopped.promise);
    const reconnect = s.connection.begin();
    await settle();
    expect(old.stop).toHaveBeenCalledOnce();
    expect(s.connection.starting).toBe(true);
    s.connection.cancel();
    for (const action of s.actions) await action();
    expect(old.cancel).not.toHaveBeenCalled();
    stopped.resolve();
    await reconnect;
    s.receivers[1]?.({ type: "ready", sessionId: "current" });
    s.store.flush();
    expect(s.handles[1]?.cancel).not.toHaveBeenCalled();
    expect(s.store.getState()).toMatchObject({ error: "", sessionId: "current", ready: true });
    s.connection.dispose();
    s.store.dispose();
  });

  it.each(["reconnect", "close"])(
    "ignores an in-flight Stop rejection after %s",
    async (action) => {
      const s = setup();
      await s.connection.begin();
      const handle = s.handles[0];
      if (!handle) throw new Error("Missing handle");
      let reject!: (error: Error) => void;
      vi.mocked(handle.cancel).mockReturnValueOnce(
        new Promise<void>((_resolve, fail) => {
          reject = fail;
        }),
      );
      s.connection.cancel();
      const cancellation = s.actions[0]?.();
      expect(handle.cancel).toHaveBeenCalledOnce();
      if (action === "reconnect") await s.connection.begin();
      else s.connection.dispose();
      reject(new Error("obsolete cancellation failed"));
      await expect(cancellation).resolves.toBeUndefined();
      expect(s.store.getState().error).toBe("");
      for (const current of s.handles.slice(1)) expect(current.cancel).not.toHaveBeenCalled();
      s.connection.dispose();
      s.store.dispose();
    },
  );
});

describe("session-bound UI operations", () => {
  it.each(["reconnect", "close"])(
    "does not run deferred options/answers after %s",
    async (replacement) => {
      const s = setup();
      await s.connection.begin();
      const action = vi.fn(async () => {});
      const completed = vi.fn();
      s.connection.runCurrent(action, completed);
      if (replacement === "reconnect") await s.connection.begin();
      else s.connection.dispose();
      await s.actions[0]?.();
      expect(action).not.toHaveBeenCalled();
      expect(completed).not.toHaveBeenCalled();
      s.connection.dispose();
      s.store.dispose();
    },
  );
  it("ignores completion of an answer from a replaced session", async () => {
    const s = setup();
    await s.connection.begin();
    const done = deferred<void>();
    const completed = vi.fn();
    s.connection.runCurrent(() => done.promise, completed);
    const operation = s.actions[0]?.();
    await s.connection.begin();
    done.resolve();
    await operation;
    expect(completed).not.toHaveBeenCalled();
    s.connection.dispose();
    s.store.dispose();
  });
});

it("does not unlock or resend an in-flight prompt on an unrelated error notification", async () => {
  const s = setup();
  await s.connection.begin();
  s.receivers[0]?.({ type: "ready", sessionId: "s" });
  s.store.flush();
  const accepted = deferred<void>();
  const handle = s.handles[0];
  if (!handle) throw new Error("Missing handle");
  vi.mocked(handle.prompt).mockReturnValueOnce(accepted.promise);
  const delivered = vi.fn();
  s.connection.submit("one", delivered);
  const sending = s.actions[0]?.();
  s.store.setState((state) => ({ ...state, error: "transport event", busy: false }));
  s.connection.submit("duplicate");
  expect(s.connection.canSubmit).toBe(false);
  expect(delivered).not.toHaveBeenCalled();
  accepted.resolve();
  await sending;
  expect(delivered).toHaveBeenCalledExactlyOnceWith(true);
  expect(handle.prompt).toHaveBeenCalledExactlyOnceWith("one");
  s.connection.dispose();
  s.store.dispose();
});
