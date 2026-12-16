// @vitest-environment happy-dom
import { afterEach, describe, expect, it, vi } from "vitest";
import { type AcpEvent, AgentStore } from "../../src/agent/store.js";
import { toolDetails } from "../../src/agent/tools/tool-details.js";
import { toolPresentation } from "../../src/agent/tools/tool-presentation.js";
import { ConversationView } from "../../src/agent/views/conversation-view.js";

const button = (label: string) => {
  const b = document.createElement("button");
  b.textContent = label;
  return b;
};
const actions = { openLocation() {}, answer() {} };
/** A Claude terminal call as it arrives: the bare tool, then its input, then its result. */
const bash = (id: string, extra: Record<string, unknown> = {}, kind = "tool_call_update") =>
  ({
    type: "update",
    update: { sessionUpdate: kind, toolCallId: id, ...extra },
  }) as AcpEvent;
const text = (value: string) =>
  ({
    type: "update",
    update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: value } },
  }) as AcpEvent;

afterEach(() => vi.useRealTimers());

describe("what each step of a turn shows", () => {
  it("labels a command with its structured input and retains the description", () => {
    const details = toolDetails({
      rawInput: { command: "A=src; sed -n 1,80p $A/a.ts", description: "  Read the\nstore  " },
    });
    expect(details.description).toBe("Read the store");
    const card = {
      id: "t",
      kind: "execute",
      title: "A=src; sed -n 1,80p $A/a.ts",
      status: "done" as const,
      locations: [],
      ...details,
    };
    expect(toolPresentation(card)).toMatchObject({
      verb: "Ran",
      target: card.command,
      detail: ["Read the store"],
    });
  });

  it("says a command is being prepared until its input arrives", () => {
    const card = {
      id: "t",
      kind: "execute",
      title: "Terminal",
      status: "pending" as const,
      locations: [],
    };
    expect(toolPresentation(card)).toMatchObject({ verb: "Preparing command…", target: "" });
    expect(toolPresentation({ ...card, command: "ls" }).target).toBe("ls");
  });

  it("does not call a command done when it was moved to the background", () => {
    const details = toolDetails({
      status: "completed",
      content: [
        {
          type: "content",
          content: { type: "text", text: "```console\nCommand running in background with ID: x1" },
        },
      ],
    });
    expect(details.background).toBe(true);
    const label = toolPresentation({
      id: "t",
      kind: "execute",
      title: "cargo test",
      status: "done",
      locations: [],
      description: "Run the tests",
      ...details,
    });
    expect(label).toMatchObject({
      verb: "In background",
      target: "cargo test",
      detail: ["Run the tests"],
    });
    expect(
      toolDetails({ content: [{ type: "content", content: { type: "text", text: "ok" } }] }),
    ).not.toHaveProperty("background");
  });

  it("shows a turn's tools by purpose, not as a permission request, in a replayed turn", () => {
    const store = new AgentStore((callback) => callback());
    const view = new ConversationView(null);
    const root = document.createElement("div");
    store.enqueue({ type: "message", role: "user", text: "explain" });
    store.enqueue(
      bash("a", { kind: "execute", status: "pending", title: "Terminal" }, "tool_call"),
    );
    view.render(root, store.getState(), button, actions);
    expect(root.textContent).toContain("Preparing command…");
    expect(root.querySelector('[data-status="pending"]')).toBeNull();
    store.enqueue(
      bash("a", { rawInput: { command: "ls crates", description: "List the crates" } }),
    );
    store.enqueue(bash("a", { status: "completed", rawOutput: "host-core" }));
    view.render(root, store.getState(), button, actions);
    expect(root.textContent).toContain("List the crates");
    expect(root.textContent).not.toContain("Preparing command…");
  });

  it("reads a short line before some work as that step's heading", () => {
    const store = new AgentStore((callback) => callback());
    const view = new ConversationView(null);
    const root = document.createElement("div");
    store.enqueue({ type: "message", role: "user", text: "explain" });
    store.enqueue(text("Ahora el lado Tauri:"));
    store.enqueue(bash("a", { kind: "execute", status: "completed", title: "ls" }, "tool_call"));
    store.enqueue(text("Here is the answer.\n\n| a | b |\n|---|---|\n| 1 | 2 |"));
    store.enqueue({ type: "update", update: { sessionUpdate: "turn_complete" } });
    view.render(root, store.getState(), button, actions);
    const [note, answer] = root.querySelectorAll('article[data-role="assistant"]');
    expect(note?.classList.contains("hilo-agent-step-note")).toBe(true);
    expect(answer?.classList.contains("hilo-agent-step-note")).toBe(false);
  });

  it("says how long the agent has been quiet, after a few seconds", () => {
    vi.useFakeTimers();
    let clock = 0;
    const store = new AgentStore((callback) => callback());
    const view = new ConversationView(null, () => clock);
    const root = document.createElement("div");
    store.enqueue({ type: "message", role: "user", text: "explain" });
    view.render(root, store.getState(), button, actions);
    const time = () => root.querySelector(".hilo-agent-live-time")?.textContent;
    expect(time()).toBe("");
    clock = 9_400;
    vi.advanceTimersByTime(1000);
    expect(time()).toBe("9s");
    // Anything new starts the count again.
    store.enqueue(text("Hola"));
    view.render(root, store.getState(), button, actions);
    expect(time()).toBe("");
    // The count is shown, not read out every second.
    expect(root.querySelector(".hilo-agent-live-time")?.getAttribute("aria-hidden")).toBe("true");
    view.dispose();
  });

  it("plays with the word for thinking, but a screen reader only hears the phase", () => {
    vi.useFakeTimers();
    let clock = 0;
    const store = new AgentStore((callback) => callback());
    const view = new ConversationView(null, () => clock);
    const root = document.createElement("div");
    store.enqueue({ type: "message", role: "user", text: "explain" });
    view.render(root, store.getState(), button, actions);
    const shown = () => root.querySelector(".hilo-agent-live-label")?.textContent;
    const spoken = () => root.querySelector(".hilo-agent-live .hilo-sr-only")?.textContent;
    expect(shown()).toBe("Thinking…");
    const words = new Set<string>();
    for (let i = 0; i < 4; i++) {
      clock += 3000;
      vi.advanceTimersByTime(1000);
      words.add(shown() ?? "");
    }
    expect(words.has("Thinking…")).toBe(false);
    expect(words.size).toBeGreaterThan(1);
    expect(spoken()).toBe("Thinking…");
    expect(root.querySelector(".hilo-agent-live-label")?.getAttribute("aria-hidden")).toBe("true");
    view.dispose();
  });
});

describe("what a group of work says it did", () => {
  it("reads shell lines as reads, searches or runs, as the agent meant them", async () => {
    const { commandAction } = await import("../../src/agent/views/activity-view.js");
    expect(commandAction("sed -n 200,461p session/connection.rs")).toBe("read");
    expect(
      commandAction("A=crates/acp; sed -n 1,124p $A/mod.rs; echo ==; sed -n 1,9p $A/x.rs"),
    ).toBe("read");
    expect(commandAction('grep -rn "fn main" crates | head -20')).toBe("search");
    expect(commandAction("cd src && ls; /usr/bin/find . -name '*.ts'")).toBe("search");
    expect(commandAction("git log --oneline -5")).toBe("read");
    expect(commandAction("cargo test -p host-core 2>&1 | tail -60")).toBe("run");
    // One command that changes something makes the whole line a run.
    expect(commandAction("cat a.txt; rm a.txt")).toBe("run");
  });

  it("sums up a finished group by kind", async () => {
    const { workSummary } = await import("../../src/agent/views/activity-view.js");
    const card = (id: string, kind: string, command?: string) => ({
      id,
      kind,
      title: id,
      status: "done" as const,
      locations: [],
      ...(command ? { command } : {}),
    });
    expect(
      workSummary([
        card("a", "execute", "sed -n 1,9p a.ts"),
        card("b", "execute", "cat b.ts"),
        card("c", "read"),
        card("d", "execute", "grep -rn x ."),
        card("e", "execute", "cargo build"),
      ]),
    ).toBe("Read 3 files, searched 1 time, ran 1 command");
    expect(workSummary([card("x", "edit"), card("y", "fetch"), card("z", "mcp")])).toBe(
      "Edited 1 file, fetched 1 page, called 1 tool",
    );
  });

  it("marks each block with the time it began, for the margin", () => {
    const store = new AgentStore(
      (callback) => callback(),
      () => Date.UTC(2026, 10, 28, 13, 27),
    );
    const view = new ConversationView(null);
    const root = document.createElement("div");
    store.enqueue({ type: "message", role: "user", text: "hola" });
    store.enqueue(bash("a", { kind: "execute", status: "completed", title: "ls" }, "tool_call"));
    store.enqueue(text("Hecho."));
    store.enqueue({ type: "update", update: { sessionUpdate: "turn_complete" } });
    view.render(root, store.getState(), button, actions);
    const times = [...root.children].map((child) => (child as HTMLElement).dataset.time ?? "");
    const shown = new Intl.DateTimeFormat(undefined, { hour: "2-digit", minute: "2-digit" }).format(
      Date.UTC(2026, 10, 28, 13, 27),
    );
    // The question, the work, the answer: each has its time.
    expect(times.filter((time) => time === shown)).toHaveLength(3);
    // Saved with the conversation, so a reopened chat still shows it.
    expect(store.getState().messages[0]?.at).toBe(Date.UTC(2026, 10, 28, 13, 27));
  });
});

describe("the time of a message saved without one", () => {
  it("is taken from the steps around it", () => {
    const at = (minute: number) => Date.UTC(2026, 10, 28, 13, minute);
    const fmt = (minute: number) =>
      new Intl.DateTimeFormat(undefined, { hour: "2-digit", minute: "2-digit" }).format(at(minute));
    const store = new AgentStore(() => {});
    const view = new ConversationView(null);
    const root = document.createElement("div");
    const tool = (id: string, minute: number) => ({
      id,
      kind: "execute",
      title: "ls",
      status: "done" as const,
      locations: [],
      startedAt: at(minute),
      durationMs: 60_000,
    });
    view.render(
      root,
      {
        ...store.getState(),
        messages: [
          { id: "q", role: "user", text: "hola", html: ["hola"] },
          { id: "note", role: "assistant", text: "Ahora el lado Tauri:", html: [] },
          { id: "end", role: "assistant", text: "Conclusión.", html: [] },
        ],
        tools: [tool("a", 10), tool("b", 20)],
        timeline: [
          { type: "message", id: "q" },
          { type: "tool", id: "a" },
          { type: "message", id: "note" },
          { type: "tool", id: "b" },
          { type: "message", id: "end" },
        ],
      },
      button,
      actions,
    );
    const time = (role: string, index = 0) =>
      (root.querySelectorAll(`article[data-role="${role}"]`)[index] as HTMLElement | undefined)
        ?.dataset.time;
    // The question: when the work after it began. The note and the conclusion: when the step
    // before each ended.
    expect(time("user")).toBe(fmt(10));
    expect(time("assistant", 0)).toBe(fmt(11));
    expect(time("assistant", 1)).toBe(fmt(21));
  });
});
