// @vitest-environment happy-dom
import { promptInputOf } from "@hilo/editor-cm6";
import { expect, it, vi } from "vitest";
import { AgentPanel } from "../../src/agent/panel.js";
import {
  type AcpEvent,
  type AgentHandle,
  type AgentHost,
  AgentStore,
} from "../../src/agent/store.js";

it("returns a queued draft on Stop and does not send it when the cancelled turn completes", async () => {
  let receive: (event: AcpEvent) => void = () => {};
  const handle: AgentHandle = {
    prompt: vi.fn(async () => undefined),
    cancel: vi.fn(async () => undefined),
    stop: vi.fn(async () => undefined),
    answer: vi.fn(async () => undefined),
  };
  const host: AgentHost = {
    start: async (_config, onEvent) => {
      receive = onEvent;
      return handle;
    },
  };
  const store = new AgentStore(() => undefined);
  const panel = new AgentPanel(document, {
    host: host,
    openLocation: async () => {},
    identity: { agentId: "codex", name: "Codex" },
    autoStart: true,
    store: store,
  });
  document.body.append(panel.element);
  const settle = async () => {
    for (let i = 0; i < 10; i++) await Promise.resolve();
  };
  await settle();
  receive({ type: "ready", sessionId: "s" });
  store.flush();
  const input = promptInputOf(panel.element.querySelector(".hilo-agent-composer .cm-editor"));
  const submit = (text: string) => {
    input?.setText(text);
    panel.element.querySelector("form")?.dispatchEvent(new Event("submit", { cancelable: true }));
  };
  submit("first");
  await settle();
  submit("keep this draft");
  expect(panel.element.textContent).toContain("Queued");
  panel.element.querySelector<HTMLButtonElement>(".hilo-agent-stop")?.click();
  await settle();
  expect(handle.cancel).toHaveBeenCalledOnce();
  store.setState((state) => ({ ...state, busy: false }));
  await settle();
  expect(handle.prompt).toHaveBeenCalledExactlyOnceWith("first");
  expect(panel.element.querySelector(".hilo-agent-composer .cm-content")?.textContent).toBe(
    "keep this draft",
  );
  expect(panel.element.textContent).not.toContain("Queued");
  panel.destroy();
});

it("does not report a late Stop failure into a reconnected panel", async () => {
  const store = new AgentStore(() => undefined);
  let rejectCancel!: (error: Error) => void;
  const cancellation = new Promise<void>((_resolve, reject) => {
    rejectCancel = reject;
  });
  const handle: AgentHandle = {
    prompt: vi.fn(async () => {}),
    cancel: vi.fn(() => cancellation),
    stop: vi.fn(async () => {}),
    answer: vi.fn(async () => {}),
  };
  const host: AgentHost = {
    start: async (_config, receive) => {
      receive({ type: "ready", sessionId: "session" });
      store.flush();
      return handle;
    },
  };
  const panel = new AgentPanel(document, {
    host: host,
    openLocation: async () => {},
    identity: { agentId: "test", name: "Test" },
    autoStart: true,
    store: store,
  });
  const settle = async () => {
    for (let i = 0; i < 10; i++) await Promise.resolve();
  };
  await settle();
  store.setState((s) => ({ ...s, busy: true }));
  panel.element.querySelector<HTMLButtonElement>(".hilo-agent-stop")?.click();
  await settle();
  expect(handle.cancel).toHaveBeenCalledOnce();
  panel.reload();
  await settle();
  expect(store.getState().ready).toBe(true);
  rejectCancel(new Error("old cancellation failed"));
  await settle();
  expect(store.getState().error).toBe("");
  panel.destroy();
});

it.each(["connect", "prompt"])(
  "keeps message and notes after %s failure, then acknowledges one retry",
  async (failure) => {
    const store = new AgentStore(() => undefined);
    const handle: AgentHandle = {
      prompt: vi.fn(async () => {}),
      cancel: vi.fn(async () => {}),
      stop: vi.fn(async () => {}),
      answer: vi.fn(async () => {}),
    };
    if (failure === "prompt") vi.mocked(handle.prompt).mockRejectedValueOnce(new Error("offline"));
    let attempts = 0;
    const host: AgentHost = {
      start: async (_config, receive) => {
        if (failure === "connect" && attempts++ === 0) throw new Error("offline");
        receive({ type: "ready", sessionId: "s" });
        store.flush();
        return handle;
      },
    };
    const panel = new AgentPanel(document, {
      host: host,
      openLocation: async () => {},
      identity: { agentId: "test", name: "Test" },
      autoStart: false,
      store: store,
    });
    const settle = async () => {
      for (let i = 0; i < 20; i++) await Promise.resolve();
    };
    const input = promptInputOf(panel.element.querySelector(".cm-editor"));
    const onSent = vi.fn();
    panel.attachNote({
      id: "note",
      label: "Review note",
      text: "keep note",
      prompt: "note context",
      onSent,
    });
    input?.setText("my message");
    const send = () =>
      panel.element.querySelector("form")?.dispatchEvent(new Event("submit", { cancelable: true }));
    send();
    send();
    await settle();
    expect(store.getState().error).toContain("offline");
    expect(input?.getText()).toBe("my message");
    expect(panel.element.textContent).toContain("keep note");
    expect(onSent).not.toHaveBeenCalled();
    send();
    await settle();
    expect(onSent).toHaveBeenCalledOnce();
    expect(input?.getText()).toBe("");
    expect(handle.prompt).toHaveBeenLastCalledWith("note context\n\nmy message");
    expect(handle.prompt).toHaveBeenCalledTimes(failure === "prompt" ? 2 : 1);
    panel.destroy();
  },
);

it("acknowledges the submitted notes without clearing a newer draft or replacement note", async () => {
  let accepted!: () => void;
  const handle: AgentHandle = {
    prompt: vi.fn(
      () =>
        new Promise<void>((resolve) => {
          accepted = resolve;
        }),
    ),
    cancel: vi.fn(async () => {}),
    stop: vi.fn(async () => {}),
    answer: vi.fn(async () => {}),
  };
  const store = new AgentStore(() => undefined);
  const host: AgentHost = {
    start: async (_config, receive) => {
      receive({ type: "ready", sessionId: "s" });
      store.flush();
      return handle;
    },
  };
  const panel = new AgentPanel(document, {
    host: host,
    openLocation: async () => {},
    identity: { agentId: "test", name: "Test" },
    autoStart: true,
    store: store,
  });
  const settle = async () => {
    for (let i = 0; i < 20; i++) await Promise.resolve();
  };
  await settle();
  const input = promptInputOf(panel.element.querySelector(".cm-editor"));
  const onSent = vi.fn();
  panel.attachNote({ id: "n", label: "Old", text: "old note", prompt: "old", onSent });
  input?.setText("first");
  panel.element.querySelector("form")?.dispatchEvent(new Event("submit", { cancelable: true }));
  await settle();
  expect(onSent).not.toHaveBeenCalled();
  input?.setText("new draft");
  panel.attachNote({ id: "n", label: "New", text: "replacement note", prompt: "new" });
  panel.element.querySelector("form")?.dispatchEvent(new Event("submit", { cancelable: true }));
  accepted();
  await settle();
  expect(onSent).toHaveBeenCalledOnce();
  expect(input?.getText()).toBe("new draft");
  expect(panel.element.textContent).toContain("replacement note");
  expect(handle.prompt).toHaveBeenCalledOnce();
  panel.destroy();
});

it("retains compatibility with the exported positional constructor", () => {
  const host: AgentHost = { start: vi.fn() };
  const store = new AgentStore(() => undefined);
  const panel = new AgentPanel(
    document,
    host,
    async () => {},
    { agentId: "test", name: "Legacy" },
    false,
    store,
  );
  expect(panel.store).toBe(store);
  expect(panel.element.getAttribute("aria-label")).toBe("Legacy");
  expect(host.start).not.toHaveBeenCalled();
  panel.destroy();
});
