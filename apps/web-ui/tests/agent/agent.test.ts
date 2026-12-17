// @vitest-environment happy-dom
import { HiloEditorView, InMemoryBinaryHostBridge, promptInputOf } from "@hilo/editor-cm6";
import { afterEach, describe, expect, it, vi } from "vitest";
import { AgentPanel } from "../../src/agent/panel.js";
import {
  type AcpEvent,
  type AgentHandle,
  type AgentHost,
  AgentStore,
} from "../../src/agent/store.js";
import { CockpitDomController, createCockpitStoreBundle } from "../../src/index.js";
import type {
  AgentRegistryHost,
  InstalledAgent,
} from "../../src/settings/agents/agent-registry.js";

afterEach(() => vi.unstubAllGlobals());
const chunk = (text: string): AcpEvent => ({
  type: "update",
  update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text } },
});
const button = (root: HTMLElement, label: string) =>
  [...root.querySelectorAll("button")].find(
    (b) => b.textContent === label || b.getAttribute("aria-label") === label,
  ) as HTMLButtonElement;
const settle = async () => {
  for (let i = 0; i < 10; i++) await Promise.resolve();
};
function host() {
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
describe("LOT-014 agent panel", () => {
  it("opens a named panel from a Settings event and starts it while preserving the editor", async () => {
    const fake = host();
    let open = (_agent: InstalledAgent) => {};
    const stop = vi.fn();
    const registry: AgentRegistryHost = {
      list: async () => ({ agents: [], installed: [], origin: "saved", refreshError: null }),
      install: async () => null,
      uninstall: async () => {},
      onOpenRequested: (listener) => {
        open = listener;
        return stop;
      },
    };
    const root = document.createElement("div");
    document.body.replaceChildren(root);
    const stores = createCockpitStoreBundle();
    const editor = new HiloEditorView({
      initialDocumentId: "file.ts",
      initialContent: "",
      ipcChannel: new InMemoryBinaryHostBridge(),
    });
    const cockpit = new CockpitDomController({
      rootContainer: root,
      stores,
      editorView: editor,
      agentHost: fake.host,
      agentRegistryHost: registry,
    });
    const view = editor.getEditorView();
    const parent = view.dom.parentElement;
    open({
      id: "claude-acp@1",
      agentId: "claude-acp",
      name: "Claude Agent",
      version: "1",
      distribution: "npm",
    });
    await settle();
    expect(fake.host.start).toHaveBeenCalledWith(
      {
        installedAgentId: "claude-acp",
        conversationId: stores.sessionsStore.getState().activeChatId,
      },
      expect.any(Function),
    );
    expect(stores.sessionsStore.getState().chats.at(-1)).toMatchObject({
      agentId: "claude-acp",
      agentName: "Claude Agent",
      title: "Claude Agent",
    });
    const tab = [...root.querySelectorAll<HTMLElement>(".hilo-header-tab")].find((tab) =>
      tab.textContent?.includes("Claude Agent"),
    );
    expect(tab?.querySelector(".hilo-registry-mark svg")).not.toBeNull();
    const chatId = stores.sessionsStore.getState().activeChatId;
    const agentPanel = root.querySelector(".hilo-agent-panel");
    tab?.querySelector<HTMLButtonElement>(".hilo-header-tab-close")?.click();
    expect(root.querySelector(".hilo-agent-panel")).toBeNull();
    expect(
      stores.sessionsStore.getState().chats.find((chat) => chat.chatId === chatId),
    ).toMatchObject({
      panelHidden: true,
    });
    stores.selectChat(chatId);
    expect(root.querySelector(".hilo-agent-panel")).toBe(agentPanel);
    expect(fake.host.start).toHaveBeenCalledOnce();
    expect(fake.handle.stop).not.toHaveBeenCalled();
    expect(editor.getEditorView()).toBe(view);
    expect(view.dom.parentElement).toBe(parent);
    cockpit.destroy();
    editor.destroy();
    root.remove();
    expect(stop).toHaveBeenCalledOnce();
  });
  it.each(["Agent missing", "Node missing", "Sandbox unavailable", "Agent launch cancelled"])(
    "shows %s and retries by installed id without a setup form",
    async (reason) => {
      const fake = host();
      vi.mocked(fake.host.start).mockRejectedValueOnce(new Error(reason));
      const panel = new AgentPanel(document, {
        host: fake.host,
        openLocation: async () => {},
        identity: {
          agentId: "codex",
          name: "Codex",
        },
      });
      expect(panel.element.textContent).not.toContain("Connecting…");
      await settle();
      expect(panel.element.textContent).toContain(reason);
      expect(panel.element.querySelector("input")).toBeNull();
      expect(panel.element.querySelector("details pre")?.textContent).toBe(reason);
      button(panel.element, "Retry").click();
      await settle();
      expect(fake.host.start).toHaveBeenCalledTimes(2);
      expect(fake.host.start).toHaveBeenLastCalledWith(
        { installedAgentId: "codex" },
        expect.any(Function),
      );
      panel.destroy();
    },
  );
  it("queues a message typed while the agent works, and sends it when the turn ends", async () => {
    const fake = host();
    // Host acceptance resolves immediately; the busy turn ends via the store below.
    const store = new AgentStore(() => undefined);
    const panel = new AgentPanel(document, {
      host: fake.host,
      openLocation: async () => {},
      identity: { agentId: "codex", name: "Codex" },
      autoStart: true,
      store: store,
    });
    document.body.replaceChildren(panel.element);
    await settle();
    fake.emit({ type: "ready", sessionId: "s" });
    store.flush();
    const output = panel.element.querySelector<HTMLElement>(".hilo-agent-output");
    if (!output) throw new Error("Agent thread is missing");
    let top = 200;
    vi.spyOn(output.firstElementChild as HTMLElement, "getBoundingClientRect").mockImplementation(
      () => new DOMRect(0, -top, 400, 1000),
    );
    Object.defineProperties(output, {
      clientHeight: { value: 400 },
      scrollHeight: { value: 1000 },
      scrollTop: {
        get: () => top,
        set: (value: number) => {
          top = Math.min(value, 600);
        },
      },
    });
    const send = (text: string) => {
      promptInputOf(panel.element.querySelector(".hilo-agent-composer .cm-editor"))?.setText(text);
      panel.element.querySelector("form")?.dispatchEvent(new Event("submit", { cancelable: true }));
    };
    send("first");
    expect(output.scrollTop).toBe(600);
    await settle();
    output.scrollTop = 300;
    output.dispatchEvent(new Event("scroll"));
    expect(button(panel.element, "Jump to bottom").hidden).toBe(false);
    send("second");
    expect(output.scrollTop).toBe(600);
    expect(button(panel.element, "Jump to bottom").hidden).toBe(true);
    expect(panel.element.textContent).toContain("Queued");
    expect(fake.handle.prompt).toHaveBeenCalledTimes(1);
    expect(fake.handle.cancel).not.toHaveBeenCalled();
    button(panel.element, "Send now").click();
    await settle();
    expect(fake.handle.cancel).toHaveBeenCalledOnce();
    store.setState((state) => ({ ...state, busy: false }));
    await settle();
    expect(fake.handle.prompt).toHaveBeenLastCalledWith("second");
    expect(panel.element.textContent).not.toContain("Queued");
    panel.destroy();
  });
  it("logs out through the Host, and reauthenticates by connecting again after it", async () => {
    const fake = host();
    const order: string[] = [];
    fake.host.signOut = vi.fn(async (id: string) => {
      order.push(`signOut:${id}`);
    });
    vi.mocked(fake.host.start).mockImplementation(async () => {
      order.push("start");
      return fake.handle;
    });
    const panel = new AgentPanel(document, {
      host: fake.host,
      openLocation: async () => {},
      identity: {
        agentId: "codex",
        name: "Codex",
      },
    });
    await settle();
    expect(panel.canSignOut()).toBe(true);
    order.length = 0;
    panel.logOut();
    await settle();
    expect(order).toEqual(["signOut:codex"]);
    order.length = 0;
    panel.reauthenticate();
    await settle();
    expect(order).toEqual(["signOut:codex", "start"]);
    order.length = 0;
    panel.reload();
    await settle();
    expect(order).toEqual(["start"]);
    expect(
      new AgentPanel(document, {
        host: host().host,
        openLocation: async () => {},
        identity: { agentId: "x", name: "X" },
        autoStart: false,
      }).canSignOut(),
    ).toBe(false);
  });
  it("restores a panel dormant until the user uses it", async () => {
    const fake = host();
    const panel = new AgentPanel(document, {
      host: fake.host,
      openLocation: async () => {},
      identity: { agentId: "codex", name: "Codex" },
      autoStart: false,
    });
    await settle();
    expect(fake.host.start).not.toHaveBeenCalled();
    panel.activate();
    await settle();
    expect(fake.host.start).toHaveBeenCalledOnce();
    panel.destroy();
  });
  it("batches tokens into one independent atomic update and escapes hostile Markdown", () => {
    const frames: (() => void)[] = [];
    const store = new AgentStore((cb) => frames.push(cb));
    for (let i = 0; i < 150; i++) store.enqueue(chunk(i === 0 ? "<script>attack()</script>" : "x"));
    expect(store.getUpdateCount()).toBe(0);
    expect(frames).toHaveLength(1);
    frames[0]?.();
    expect(store.getUpdateCount()).toBe(1);
    expect(store.getState().messages).toHaveLength(1);
    expect(store.getState().messages[0]?.html.join("")).toContain("&lt;script&gt;");
    store.dispose();
    store.enqueue(chunk("late"));
    expect(store.getUpdateCount()).toBe(1);
  });
  it("bounds tool previews without charging discarded output against the display budget", () => {
    const frames: Array<() => void> = [];
    const store = new AgentStore((cb) => frames.push(cb));
    const image = "A".repeat(3 * 1024 * 1024);
    for (const id of ["a", "b"]) {
      store.enqueue({
        type: "update",
        update: {
          sessionUpdate: "tool_call_update",
          toolCallId: id,
          title: "Read a.png",
          kind: "read",
          status: "completed",
          content: [{ type: "content", content: { type: "image", data: image } }],
          rawOutput: image,
        },
      });
      for (const run of frames.splice(0)) run();
    }
    expect(store.getState().error).toBe("");
    expect(store.getState().tools.map((tool) => tool.status)).toEqual(["done", "done"]);
    // Retained text still has a bound.
    store.enqueue({ type: "message", role: "assistant", text: "x".repeat(3 * 1024 * 1024) });
    expect(store.getState().error).toContain("display limit");
  });
  it("merges plans, tools and proposals, filters unsafe locations, clears permissions on stop", () => {
    const store = new AgentStore(() => undefined);
    store.enqueue({
      type: "update",
      update: { sessionUpdate: "plan", entries: [{ content: "Test", status: "completed" }] },
    });
    store.enqueue({
      type: "update",
      update: {
        sessionUpdate: "tool_call",
        toolCallId: "t",
        title: "Read",
        kind: "read",
        status: "pending",
        locations: [{ path: "../.env" }, { path: "src/file.ts", line: 8 }],
      },
    });
    store.enqueue({
      type: "update",
      update: { sessionUpdate: "tool_call_update", toolCallId: "t", status: "completed" },
    });
    store.enqueue({ type: "permission", id: "p", reason: "Approval required", options: [] });
    store.flush();
    expect(store.getState().tools[0]).toMatchObject({
      title: "Read",
      status: "done",
      locations: [{ path: "src/file.ts", line: 8 }],
    });
    expect(store.getState().plan[0]?.status).toBe("completed");
    store.enqueue({ type: "stopped", reason: "Cancelled" });
    store.flush();
    expect(store.getState().permissions).toEqual([]);
    expect(store.getState().ready).toBe(false);
  });
  it("sends attached notes ahead of the next message and shows them as cards until then", async () => {
    const fake = host();
    const store = new AgentStore(() => undefined);
    const panel = new AgentPanel(document, {
      host: fake.host,
      openLocation: vi.fn(async () => undefined),
      identity: { agentId: "codex", name: "Codex" },
      autoStart: true,
      store: store,
    });
    document.body.append(panel.element);
    await settle();
    fake.emit({ type: "ready", sessionId: "s" });
    store.flush();
    await settle();
    const sent = vi.fn();
    const removed = vi.fn();
    panel.attachNote({
      id: "n1",
      label: "01.cpp:6",
      text: "use long long",
      prompt: "In 01.cpp, line 6:\nuse long long",
      onSent: sent,
    });
    const dropped = panel.attachNote({
      id: "n2",
      label: "02.cpp:3",
      text: "keep it",
      prompt: "In 02.cpp, line 3:\nkeep it",
      onRemoved: removed,
    });
    const cards = () =>
      [...panel.element.querySelectorAll<HTMLElement>(".hilo-agent-attachment")].map(
        (card) => card.textContent,
      );
    expect(cards()).toEqual(["use long long01.cpp:6", "keep it02.cpp:3"]);
    // A card with somewhere to go opens it on click (not on its ×).
    const opened = vi.fn();
    panel.attachNote({ id: "n4", label: "04.cpp:2", text: "go", prompt: "q", onOpen: opened });
    const card = panel.element.querySelector<HTMLElement>('[data-attachment-id="n4"]');
    expect(card?.getAttribute("role")).toBe("button");
    card?.click();
    expect(opened).toHaveBeenCalledOnce();
    card?.querySelector<HTMLButtonElement>(".hilo-agent-attachment-remove")?.click();
    expect(opened).toHaveBeenCalledOnce();
    // Taken back from the review (its ×): the card goes; with the card's own ×, the review hears.
    dropped?.();
    expect(cards()).toEqual(["use long long01.cpp:6"]);
    expect(removed).not.toHaveBeenCalled();
    panel.attachNote({ id: "n3", label: "03.cpp:1", text: "x", prompt: "p", onRemoved: removed });
    panel.element
      .querySelector<HTMLButtonElement>('[data-attachment-id="n3"] .hilo-agent-attachment-remove')
      ?.click();
    expect(removed).toHaveBeenCalledOnce();
    // A note alone can be sent; with text, the note comes first.
    promptInputOf(panel.element.querySelector(".hilo-agent-composer .cm-editor"))?.setText(
      "Fix it",
    );
    panel.element.querySelector("form")?.dispatchEvent(new Event("submit", { cancelable: true }));
    await settle();
    expect(fake.handle.prompt).toHaveBeenCalledExactlyOnceWith(
      "In 01.cpp, line 6:\nuse long long\n\nFix it",
    );
    expect(sent).toHaveBeenCalledOnce();
    expect(cards()).toEqual([]);
    expect(
      promptInputOf(panel.element.querySelector(".hilo-agent-composer .cm-editor"))?.getText(),
    ).toBe("");
    panel.destroy();
  });
  it("sends prompts, shows a read-only diff, opens a location, answers once and cancels", async () => {
    const fake = host();
    const open = vi.fn(async () => undefined);
    const store = new AgentStore(() => undefined);
    const panel = new AgentPanel(document, {
      host: fake.host,
      openLocation: open,
      identity: { agentId: "codex", name: "Codex" },
      autoStart: true,
      store: store,
    });
    document.body.append(panel.element);
    expect(panel.element.querySelector("details")).toBeNull();
    await settle();
    expect(fake.host.start).toHaveBeenCalledWith(
      { installedAgentId: "codex" },
      expect.any(Function),
    );
    expect(panel.element.querySelector("textarea")).toBeNull();
    expect(panel.element.querySelector(".cm-content")?.getAttribute("spellcheck")).toBe("false");
    promptInputOf(panel.element.querySelector(".hilo-agent-composer .cm-editor"))?.setText(
      "Repair tests",
    );
    panel.element.querySelector("form")?.dispatchEvent(new Event("submit", { cancelable: true }));
    await settle();
    expect(fake.handle.prompt).not.toHaveBeenCalled();
    expect(panel.element.textContent).toContain("Reconnecting to the agent…");
    fake.emit({ type: "ready", sessionId: "s" });
    store.flush();
    await settle();
    expect(fake.handle.prompt).toHaveBeenCalledExactlyOnceWith("Repair tests");
    fake.emit({
      type: "proposedEdit",
      edit: {
        id: "e",
        path: "src/file.ts",
        baseContentHash: "abc",
        oldText: "old 🦀",
        newText: "new 🦀",
      },
    });
    fake.emit({ type: "permission", id: "p", reason: "Review exact call", options: [] });
    store.flush();
    expect(
      [...panel.element.querySelectorAll(".hilo-agent-diff-text")].map((line) => line.textContent),
    ).toEqual(["old 🦀", "new 🦀"]);
    expect(
      [...panel.element.querySelectorAll(".hilo-agent-diff-prefix")].map(
        (mark) => mark.textContent,
      ),
    ).toEqual(["-", "+"]);
    // The proposal is read-only; only the prompt (a CodeMirror field) is editable.
    expect(panel.element.querySelector(".hilo-agent-output [contenteditable]")).toBeNull();
    // The link shows the file's name; its full place is the tooltip.
    panel.element.querySelector<HTMLButtonElement>('button[title="src/file.ts:1"]')?.click();
    await settle();
    expect(open).toHaveBeenCalledWith("src/file.ts", 1);
    button(panel.element, "Allow once").click();
    await settle();
    expect(fake.handle.answer).toHaveBeenCalledWith("p", true);
    fake.emit({
      type: "permission",
      id: "agent-choice",
      reason: "Choose the agent policy",
      options: [
        { optionId: "once-id", name: "Allow once", kind: "allow_once" },
        { optionId: "always-id", name: "Allow for this session", kind: "allow_always" },
      ],
    });
    store.flush();
    button(panel.element, "Allow for this session").click();
    await settle();
    expect(fake.handle.answer).toHaveBeenCalledWith("agent-choice", "always-id");
    button(panel.element, "Cancel").click();
    await settle();
    expect(fake.handle.cancel).toHaveBeenCalledOnce();
    panel.destroy();
    expect(fake.handle.stop).toHaveBeenCalledOnce();
  });
  it("streaming in the mounted cockpit preserves the exact EditorView and mount container", async () => {
    const frames: FrameRequestCallback[] = [];
    vi.stubGlobal("requestAnimationFrame", (cb: FrameRequestCallback) => {
      frames.push(cb);
      return frames.length;
    });
    const fake = host();
    const root = document.createElement("div");
    document.body.append(root);
    const stores = createCockpitStoreBundle({
      initialChats: [
        {
          kind: "agent",
          chatId: "installed",
          title: "Codex",
          modelName: "Codex",
          agentId: "codex",
          agentName: "Codex",
          validationState: "UnchangedBlue",
        },
      ],
    });
    const editor = new HiloEditorView({
      initialDocumentId: "src/file.ts",
      initialContent: "const a = 1;",
      ipcChannel: new InMemoryBinaryHostBridge(),
    });
    const cockpit = new CockpitDomController({
      rootContainer: root,
      stores,
      editorView: editor,
      agentHost: fake.host,
    });
    const instance = editor.getEditorView();
    const parent = instance.dom.parentElement;
    const zone4Updates = stores.inspectorStore.getUpdateCount();
    // A restored chat has no Connect step: getting ready to type connects it.
    expect(button(root, "Connect")).toBeUndefined();
    root
      .querySelector(".hilo-agent-composer .cm-content")
      ?.dispatchEvent(new FocusEvent("focusin", { bubbles: true }));
    await settle();
    expect(fake.host.start).toHaveBeenCalled();
    for (let i = 0; i < 150; i++) fake.emit(chunk("token "));
    for (const frame of frames.splice(0)) frame(16);
    expect(root.querySelector(".hilo-agent-output")?.textContent).toContain("token");
    expect(editor.getEditorView()).toBe(instance);
    expect(instance.dom.parentElement).toBe(parent);
    expect(editor.getStoreSnapshot().mountCount).toBe(1);
    expect(stores.inspectorStore.getUpdateCount()).toBe(zone4Updates);
    cockpit.destroy();
    editor.destroy();
    root.remove();
  });
  it("renders LOT 14-D dormant proposals, blocks stale base mismatches, reconciles intents without auto-retry, and preserves the CodeMirror singleton", async () => {
    const fake = host();
    const verifyProposal = vi
      .fn()
      .mockResolvedValueOnce({
        type: "staleBaseMismatch" as const,
        setId: "set-stale",
        mismatch: {
          path: "src/stale.ts",
          expectedBlake3: "1111111111111111",
          actualBlake3: "2222222222222222",
          reason: "unsaved Rope buffer lost on crash",
        },
      })
      .mockResolvedValueOnce({
        type: "reviewReady" as const,
        reviewId: "review-1",
        verdict: "ValidatedGreen",
      });
    const dismissProposal = vi.fn(async () => undefined);
    const reconcileIntent = vi.fn(async () => undefined);
    fake.host.recovery = {
      snapshot: vi.fn(async () => ({
        proposals: [
          {
            setId: "set-stale",
            conversationId: "chat-rec",
            taskId: "acp-stale",
            agentId: "codex",
            createdAtMs: 10,
            state: "dormantPending" as const,
            edits: [
              {
                id: "e1",
                path: "src/stale.ts",
                baseContentHash: "1111111111111111",
                oldText: "const x = 1;\n",
                newText: "const x = 2;\n",
              },
            ],
          },
          {
            setId: "set-valid",
            conversationId: "chat-rec",
            taskId: "acp-valid",
            agentId: "codex",
            createdAtMs: 20,
            state: "dormantPending" as const,
            edits: [
              {
                id: "e2",
                path: "src/valid.ts",
                baseContentHash: "3333333333333333",
                oldText: "export const ok = false;\n",
                newText: "export const ok = true;\n",
              },
            ],
          },
        ],
        intents: [
          {
            taskId: "task-inflight",
            idempotencyKey: "acp:1:cmd-1",
            toolName: "run_sandbox_command",
            state: "requiresReconciliation" as const,
            reservedTokens: 0,
            reservedCostUsdMicros: 0,
            reservedCpuMs: 6000,
            reservedToolCalls: 1,
            recordedAtMs: 15,
          },
        ],
      })),
      verifyProposal,
      dismissProposal,
      reconcileIntent,
    };

    const root = document.createElement("div");
    document.body.append(root);
    const stores = createCockpitStoreBundle({
      initialChats: [
        {
          kind: "agent",
          chatId: "chat-rec",
          title: "Codex",
          modelName: "Codex",
          agentId: "codex",
          agentName: "Codex",
          validationState: "UnchangedBlue",
        },
      ],
    });
    const editor = new HiloEditorView({
      initialDocumentId: "src/valid.ts",
      initialContent: "export const ok = false;\n",
      ipcChannel: new InMemoryBinaryHostBridge(),
    });
    const cockpit = new CockpitDomController({
      rootContainer: root,
      stores,
      editorView: editor,
      agentHost: fake.host,
    });
    const cmInstance = editor.getEditorView();
    const cmParent = cmInstance.dom.parentElement;
    const zone4Updates = stores.inspectorStore.getUpdateCount();

    await settle();
    // Invariant #1: while an interrupted intent requires reconciliation, nothing auto-starts.
    expect(fake.host.start).not.toHaveBeenCalled();
    expect(root.querySelectorAll(".hilo-agent-recovery-card").length).toBe(2);
    expect(root.querySelectorAll(".hilo-agent-reconcile-card").length).toBe(1);

    // First proposal diverges -> transitions to staleBaseMismatch and removes Verify button on that card.
    const staleCard = root.querySelectorAll<HTMLElement>(".hilo-agent-recovery-card")[0];
    if (!staleCard) throw new Error("missing stale proposal card");
    button(staleCard, "Verify with Judge").click();
    await settle();
    expect(verifyProposal).toHaveBeenCalledWith("set-stale", undefined);
    const updatedStaleCard = root.querySelector<HTMLElement>(
      '.hilo-agent-recovery-card[data-proposal-state="staleBaseMismatch"]',
    );
    if (!updatedStaleCard) throw new Error("missing updated stale proposal card");
    expect(updatedStaleCard.textContent).toContain("unsaved Rope buffer lost on crash");
    expect(
      [...updatedStaleCard.querySelectorAll("button")].some(
        (b) => b.textContent === "Verify with Judge",
      ),
    ).toBe(false);
    button(updatedStaleCard, "Dismiss").click();
    await settle();
    expect(dismissProposal).toHaveBeenCalledWith("set-stale", undefined);

    // Second proposal matches -> handed to LOT-015 Judge review queue.
    const validCard = root.querySelector<HTMLElement>(".hilo-agent-recovery-card");
    if (!validCard) throw new Error("missing valid proposal card");
    button(validCard, "Verify with Judge").click();
    await settle();
    expect(verifyProposal).toHaveBeenCalledWith("set-valid", undefined);
    expect(root.querySelectorAll(".hilo-agent-recovery-card").length).toBe(0);

    // Reconcile the uncertain ToolBroker intent by aborting and releasing its reserved budget.
    const intentCard = root.querySelector<HTMLElement>(".hilo-agent-reconcile-card");
    if (!intentCard) throw new Error("missing intent reconciliation card");
    button(intentCard, "Abort & Release Budget").click();
    await settle();
    expect(reconcileIntent).toHaveBeenCalledWith({
      taskId: "task-inflight",
      idempotencyKey: "acp:1:cmd-1",
      resolution: "reconciledAborted",
    });
    expect(root.querySelectorAll(".hilo-agent-reconcile-card").length).toBe(0);

    // CodeMirror 6 singleton and Zone 4 isolation remained untouched throughout recovery.
    expect(editor.getEditorView()).toBe(cmInstance);
    expect(cmInstance.dom.parentElement).toBe(cmParent);
    expect(editor.getStoreSnapshot().mountCount).toBe(1);
    expect(stores.inspectorStore.getUpdateCount()).toBe(zone4Updates);

    cockpit.destroy();
    editor.destroy();
    root.remove();
  });

  it("announces accessible connection status transitions and renders actionable redacted diagnostics", async () => {
    const fake = host();
    fake.host.signOut = vi.fn(async () => undefined);
    const openSettings = vi.fn();
    let resolveStart: ((value: AgentHandle) => void) | undefined;
    vi.mocked(fake.host.start).mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          resolveStart = resolve;
        }),
    );

    const store = new AgentStore(() => undefined);
    const panel = new AgentPanel(document, {
      host: fake.host,
      openLocation: async () => undefined,
      identity: { agentId: "claude-acp", name: "Claude Code" },
      autoStart: false,
      store,
      openSettings,
    });
    const badge = () => panel.element.querySelector<HTMLElement>(".hilo-agent-connection-status");

    // Dormant idle state hides the status badge (no "Connect" prompt noise).
    expect(panel.element.dataset.connectionStatus).toBe("idle");
    expect(badge()?.hidden).toBe(true);
    expect(badge()?.getAttribute("aria-live")).toBe("polite");

    // Activating enters "connecting".
    panel.activate();
    await settle();
    expect(panel.element.dataset.connectionStatus).toBe("connecting");
    expect(badge()?.hidden).toBe(false);
    expect(badge()?.textContent).toBe("Connecting");

    resolveStart?.(fake.handle);
    await settle();

    // Auth prompt enters "authenticating".
    store.enqueue({
      type: "authChoice",
      methods: [{ id: "api-key", name: "Anthropic API Key" }],
    });
    store.flush();
    expect(panel.element.dataset.connectionStatus).toBe("authenticating");
    expect(badge()?.textContent).toBe("Authenticating");
    button(panel.element, "Configure API key in Settings").click();
    expect(openSettings).toHaveBeenCalledWith("external-agents");

    // Completing session handshake enters "connected".
    store.chose();
    store.enqueue({ type: "ready", sessionId: "session-1" });
    store.flush();
    expect(panel.element.dataset.connectionStatus).toBe("connected");
    expect(badge()?.textContent).toBe("Connected");

    // Missing binary failure surfaces "missing-binary" badge + External Agents quick action.
    store.enqueue({
      type: "stopped",
      reason: "spawn claude-code-acp ENOENT",
      failed: true,
    });
    store.flush();
    expect(panel.element.dataset.connectionStatus).toBe("missing-binary");
    expect(badge()?.textContent).toBe("Missing binary");
    expect(panel.element.querySelector(".hilo-agent-diagnostic-title")?.textContent).toBe(
      "Claude Code binary or runtime not found",
    );
    button(panel.element, "Open External Agents").click();
    expect(openSettings).toHaveBeenCalledTimes(2);

    // Auth failure redacts secrets in <details> and offers "Sign in again".
    store.enqueue({
      type: "stopped",
      reason: "401 Unauthorized: Bearer sk-ant-api03-supersecretvalue123456",
      failed: true,
    });
    store.flush();
    expect(panel.element.dataset.connectionStatus).toBe("error");
    expect(badge()?.textContent).toBe("Error");
    expect(panel.element.textContent).not.toContain("sk-ant-api03-supersecretvalue123456");
    expect(panel.element.querySelector("details pre")?.textContent).toContain("[REDACTED]");
    button(panel.element, "Sign in again").click();
    await settle();
    expect(fake.host.signOut).toHaveBeenCalledWith("claude-acp");
    expect(fake.host.start).toHaveBeenCalledTimes(2);

    panel.destroy();
  });
});
