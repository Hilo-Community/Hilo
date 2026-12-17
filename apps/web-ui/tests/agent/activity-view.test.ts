// @vitest-environment happy-dom
import { describe, expect, it, vi } from "vitest";
import { type AgentState, AgentStore, type ToolCard } from "../../src/agent/store.js";
import { ToolCardView } from "../../src/agent/tools/tool-card-view.js";
import { toolPresentation } from "../../src/agent/tools/tool-presentation.js";
import {
  WorkGroupView,
  activityEntries,
  workDuration,
  workSummary,
} from "../../src/agent/views/activity-view.js";
import { fileChanges } from "../../src/agent/views/changes-view.js";
import { ConversationView } from "../../src/agent/views/conversation-view.js";

const tool = (id: string, kind: string, status: ToolCard["status"] = "done"): ToolCard => ({
  id,
  kind,
  status,
  title: `${kind} target`,
  locations: [],
});
const button = (label: string, click: () => void) => {
  const node = document.createElement("button");
  node.textContent = label;
  node.onclick = click;
  return node;
};
const actions = { openLocation: vi.fn(), answer: vi.fn() };
const timeline = (tools: ToolCard[]) => tools.map(({ id }) => ({ type: "tool" as const, id }));

function setup(tools: ToolCard[], extra: Partial<AgentState> = {}) {
  const root = document.createElement("div");
  document.body.append(root);
  const view = new ConversationView();
  const state: AgentState = {
    ...new AgentStore(() => {}).getState(),
    tools,
    timeline: timeline(tools),
    ...extra,
  };
  const render = (next: AgentState = state) => view.render(root, next, button, actions);
  render();
  return { root, state, render, view };
}

describe("work groups", () => {
  it("shows a location-only edit echo once, using the adjacent Host proposal", () => {
    const path = "src/05.cpp";
    const echo = { ...tool("agent-edit", "edit"), locations: [{ path, line: 1 }] };
    const proposal = {
      ...tool("mcp-1", "edit"),
      edit: { id: "mcp-1", path, baseContentHash: "base", oldText: "old", newText: "new" },
    };
    const other = { ...echo, id: "other", locations: [{ path: "src/06.cpp", line: 1 }] };
    const calls = [echo, proposal, other];
    const byId = new Map(calls.map((entry) => [entry.id, entry]));
    expect(activityEntries(timeline(calls), byId, "none").map(({ id }) => id)).toEqual([
      proposal.id,
      other.id,
    ]);
    const [group] = activityEntries(timeline(calls), byId, "all");
    expect(group?.type === "work" ? group.tools.map(({ id }) => id) : []).toEqual([
      proposal.id,
      other.id,
    ]);
    const separateTurns = [
      { type: "tool" as const, id: echo.id },
      { type: "message" as const, id: "user" },
      { type: "tool" as const, id: proposal.id },
    ];
    expect(activityEntries(separateTurns, byId, "none")).toEqual(separateTurns);
  });

  const header = (root: HTMLElement) =>
    root.querySelector(".hilo-agent-work > button") as HTMLButtonElement;

  it("groups every tool and thought between two messages, and keeps file changes apart", () => {
    const tools = [
      tool("a", "read"),
      tool("b", "execute"),
      tool("c", "edit"),
      tool("d", "search"),
      tool("e", "fetch"),
    ];
    const entries = activityEntries(
      [
        { type: "thought", id: "t0" },
        ...timeline(tools.slice(0, 3)),
        { type: "message", id: "m" },
        ...timeline(tools.slice(3, 4)),
        { type: "thought", id: "t" },
        ...timeline(tools.slice(4)),
      ],
      new Map(tools.map((tool) => [tool.id, tool])),
    );
    expect(entries.map((entry) => entry.type)).toEqual(["work", "tool", "message", "work"]);
    expect(entries[0]).toMatchObject({
      id: "t0",
      items: [{ type: "thought" }, { tool: { id: "a" } }, { tool: { id: "b" } }],
    });
    expect(entries[3]).toMatchObject({
      items: [{ tool: { id: "d" } }, { type: "thought", id: "t" }, { tool: { id: "e" } }],
    });
    // An edit proposal keeps its own review card, even if an agent changes its reported kind.
    const edit = {
      ...tool("edit", "read"),
      edit: { id: "edit", path: "a", baseContentHash: "h", oldText: "a", newText: "b" },
    };
    expect(activityEntries(timeline([edit]), new Map([[edit.id, edit]]))[0]?.type).toBe("tool");
  });

  it("shows one Host result per proposal, with the reason for rejected attempts", () => {
    const failed = { ...tool("exec-1", "execute", "failed"), title: "mcp.hilo.propose_edit" };
    const relayed = {
      ...tool("mcp-1", "propose_edit", "failed"),
      reason: "The supplied old_text does not match the project snapshot.",
      locations: [{ path: "02.2.cpp", line: 1 }],
    };
    const edit = {
      ...tool("edit", "edit"),
      edit: { id: "edit", path: "a", baseContentHash: "h", oldText: "a", newText: "b" },
    };
    const echo = {
      ...tool("acp-1", "edit"),
      title: "hilo-propose_edit",
      locations: relayed.locations,
    };
    const all = [failed, relayed, echo, edit];
    const entries = activityEntries(
      timeline(all),
      new Map(all.map((entry) => [entry.id, entry])),
      "none",
    );
    expect(entries.map((entry) => entry.id)).toEqual(["mcp-1", "edit"]);
    expect(workSummary([relayed, edit])).toBe("Proposed 1 edit, proposal failed");
    expect(fileChanges(all).map(({ path }) => path)).toEqual(["a"]);
    expect(toolPresentation(edit).verb).toBe("Proposed edit");
    const failedCard = new ToolCardView(document).update(relayed, actions.openLocation);
    expect(failedCard.textContent).toContain("Proposal failed");
    expect(failedCard.textContent).toContain("02.2.cpp");
    expect(failedCard.textContent).toContain(relayed.reason);
  });

  it("hides the MCP relay's echo of a call the agent shows itself, unless it was refused", () => {
    const own = tool("exec-1", "execute");
    const echo = tool("mcp-1", "query_local_mcp");
    const refused = tool("mcp-2", "query_local_mcp", "denied");
    const all = [own, echo, refused];
    const [work] = activityEntries(timeline(all), new Map(all.map((t) => [t.id, t])));
    expect(work?.type === "work" && work.tools.map((t) => t.id)).toEqual(["exec-1", "mcp-2"]);
  });

  it("says Working… and stays open while it is the turn's latest step, then how many steps it completed", () => {
    const timed = (id: string, kind: string, startedAt: number, durationMs: number) => ({
      ...tool(id, kind),
      startedAt,
      durationMs,
    });
    const { root, state, render } = setup([
      timed("a", "read", 1_000, 500),
      { ...timed("b", "execute", 2_000, 0), status: "running" as const },
    ]);
    render({ ...state, busy: true });
    expect(header(root).textContent).toContain("Working…");
    expect(header(root).getAttribute("aria-expanded")).toBe("true");
    expect(root.querySelectorAll(".hilo-agent-work [role=listitem]")).toHaveLength(2);
    render({
      ...state,
      busy: false,
      tools: [timed("a", "read", 1_000, 500), timed("b", "execute", 2_000, 9_200)],
    });
    expect(header(root).textContent).toContain("Read 1 file, ran 1 command");
    expect(header(root).title).toBe("Worked for 10s");
    expect(header(root).getAttribute("aria-expanded")).toBe("false");
    root.remove();
  });

  it("follows a turn: Thinking…, text, Exploring… with the tools under it, closed by text", () => {
    const store = new AgentStore(
      (callback) => callback(),
      () => 0,
    );
    const root = document.createElement("div");
    const view = new ConversationView();
    const render = () => view.render(root, store.getState(), button, actions);
    const live = () => root.querySelector(".hilo-agent-live-label")?.textContent;
    const update = (u: Record<string, unknown>) => store.enqueue({ type: "update", update: u });

    store.enqueue({ type: "message", role: "user", text: "check the logs" });
    render();
    expect(live()).toBe("Thinking…");

    update({ sessionUpdate: "agent_message_chunk", content: { type: "text", text: "Looking" } });
    render();
    // The text streams above; the live line stays under it.
    expect(root.lastElementChild?.className).toBe("hilo-agent-live");
    expect(live()).toBe("Thinking…");

    update({
      sessionUpdate: "tool_call",
      toolCallId: "r1",
      kind: "execute",
      title: "cat a.txt",
      status: "in_progress",
    });
    render();
    expect(live()).toBe("Exploring…");
    expect(header(root).textContent).toContain("Working…");
    expect(root.querySelector(".hilo-agent-work .hilo-agent-tool")).not.toBeNull();

    update({ sessionUpdate: "tool_call_update", toolCallId: "r1", status: "completed" });
    render();
    expect(live()).toBe("Thinking…");

    update({ sessionUpdate: "agent_message_chunk", content: { type: "text", text: "Found it" } });
    render();
    expect(header(root).textContent).toMatch(/Read|Searched|Ran|Called/);
    expect(header(root).getAttribute("aria-expanded")).toBe("false");

    update({
      sessionUpdate: "tool_call",
      toolCallId: "r2",
      kind: "search",
      title: "grep",
      status: "in_progress",
    });
    render();
    expect(root.querySelectorAll(".hilo-agent-work")).toHaveLength(2);
    expect(live()).toBe("Exploring…");

    store.enqueue({
      type: "update",
      update: { sessionUpdate: "turn_complete", stopReason: "end_turn" },
    });
    render();
    expect(root.querySelector(".hilo-agent-live")).toBeNull();
  });

  it("times a group from its first start to its last end, and adds steps saved without a start", () => {
    const timed = { ...tool("a", "read"), startedAt: 1_000, durationMs: 400 };
    const later = { ...tool("b", "execute"), startedAt: 3_000, durationMs: 2_000 };
    expect(workDuration([timed, later], [])).toBe(4_000);
    // An older saved conversation kept durations only.
    const old = { ...tool("c", "execute"), durationMs: 1_500 };
    expect(workDuration([old], [{ startedAt: 0, durationMs: 500 }])).toBe(2_000);
    expect(workDuration([tool("d", "read")], [])).toBeUndefined();
  });

  it("keeps a lone thought as its own row, without a group", () => {
    const { root, state, render } = setup([]);
    render({
      ...state,
      thoughts: [{ id: "t", text: "plan", startedAt: 0, durationMs: 3000, running: false }],
      timeline: [{ type: "thought", id: "t" }],
    });
    expect(root.querySelector(".hilo-agent-work")).toBeNull();
    expect(root.querySelector(".hilo-agent-thinking")?.textContent).toContain("Thought for 3s");
    root.remove();
  });

  it("preserves manual disclosure and nested tool focus as a group grows", () => {
    const { root, state, render } = setup([tool("a", "search", "running")]);
    render({ ...state, busy: true });
    header(root).click();
    expect(header(root).getAttribute("aria-expanded")).toBe("false");
    header(root).click();
    const nested = root.querySelector(".hilo-agent-tool > button") as HTMLButtonElement;
    render({ ...state, busy: true, tools: [{ ...tool("a", "search"), output: "one\ntwo" }] });
    nested.focus();
    nested.click();
    const read = tool("b", "read");
    render({
      ...state,
      busy: false,
      tools: [{ ...tool("a", "search"), output: "one\ntwo\nthree" }, read],
      timeline: [...state.timeline, ...timeline([read])],
    });
    expect(root.querySelector(".hilo-agent-tool > button")).toBe(nested);
    expect(document.activeElement).toBe(nested);
    expect(nested.getAttribute("aria-expanded")).toBe("true");
    // The reader opened it: it stays open after the turn, a click always wins.
    expect(header(root).getAttribute("aria-expanded")).toBe("true");
    root.remove();
  });

  it("stays open while a tool waits for permission, and keeps a failure visible in its row", () => {
    const asked = { type: "permission" as const, id: "p", reason: "Read a.ts?", options: [] };
    const { root } = setup([tool("a", "read", "pending")], { permissions: [asked] });
    expect(root.querySelector(".hilo-agent-work")?.getAttribute("data-status")).toBe("pending");
    expect(header(root).getAttribute("aria-expanded")).toBe("true");
    root.remove();
    // Without a question on screen, "pending" only means its input is still being written.
    const writing = setup([tool("a", "read", "pending")]);
    expect(writing.root.querySelector(".hilo-agent-work")?.getAttribute("data-status")).toBe(
      "running",
    );
    expect(writing.root.textContent).not.toContain("!");
    writing.root.remove();
    const failed = setup([tool("b", "execute", "failed")]);
    expect(failed.root.querySelector(".hilo-agent-work")?.getAttribute("data-status")).toBe(
      "failed",
    );
    expect(failed.root.querySelector(".hilo-agent-tool")?.getAttribute("data-status")).toBe(
      "failed",
    );
    failed.root.remove();
  });

  it("does not merge across messages and clears group disclosures on reset", () => {
    const { root, state, view } = setup([tool("a", "read"), tool("b", "search")]);
    view.render(
      root,
      {
        ...state,
        messages: [{ id: "m", role: "assistant", text: "Next", html: ["Next"] }],
        timeline: [
          { type: "tool", id: "a" },
          { type: "message", id: "m" },
          { type: "tool", id: "b" },
        ],
      },
      button,
      actions,
    );
    const shown = [...root.children].filter(
      (el) => !el.classList.contains("hilo-agent-response-actions"),
    );
    expect(shown).toHaveLength(3);
    expect(shown[1]?.textContent).toBe("Next");
    (root.querySelector("button") as HTMLButtonElement).click();
    view.render(root, { ...state, tools: [], timeline: [] }, button, actions);
    view.render(root, state, button, actions);
    expect(root.querySelector("button")?.getAttribute("aria-expanded")).toBe("false");
    root.remove();
  });
});

describe("a command that ends", () => {
  it("folds at once when its output arrives with its end, so the conversation never jolts", () => {
    const view = new ToolCardView(document);
    const running = { ...tool("cmd", "execute", "running"), command: "ls -a" };
    view.update(running, vi.fn());
    expect(view.card.element.dataset.open).toBe("true");
    // The whole output and the end in one update: folded without the animation.
    view.update({ ...running, status: "done", output: ".\n..\n01.cpp\n" }, vi.fn());
    expect(view.card.element.dataset.open).toBe("false");
    expect(view.card.element.dataset.instant).toBe("");
  });
  it("still animates a fold when nothing new arrived with it", () => {
    const view = new ToolCardView(document);
    const running = { ...tool("cmd", "execute", "running"), command: "ls", output: "a\n" };
    view.update(running, vi.fn());
    view.update({ ...running, status: "done" }, vi.fn());
    expect(view.card.element.dataset.open).toBe("false");
    expect(view.card.element.dataset.instant).toBeUndefined();
  });
  it("folds an active work group at once when assistant text closes it mid-turn", () => {
    const group = new WorkGroupView(document);
    const step = document.createElement("article");
    const runningTool = tool("a", "read", "done");
    group.update([runningTool], [step], true, undefined);
    expect(group.card.element.dataset.open).toBe("true");
    group.update([runningTool], [step], false, 1200);
    expect(group.card.element.dataset.open).toBe("false");
    expect(group.card.element.dataset.instant).toBe("");
  });
});

describe("ACP thinking tools", () => {
  it("uses Thinking/Thought with the real title and bounded summary, without Calling", () => {
    const view = new ToolCardView(document);
    const thinking = {
      ...tool("think", "think", "running"),
      title: "Guardian Review",
      output: "<script>Review the proposal</script>",
    };
    const element = view.update(thinking, vi.fn());
    expect(toolPresentation(thinking)).toMatchObject({
      verb: "Thinking…",
      target: "Guardian Review",
    });
    expect(element.classList.contains("hilo-agent-activity")).toBe(true);
    expect(element.textContent).not.toContain("Calling");
    expect(element.querySelector("script")).toBeNull();
    expect(view.card.header.getAttribute("aria-expanded")).toBe("true");
    view.update({ ...thinking, status: "done" }, vi.fn());
    expect(view.card.header.textContent).toContain("Thought");
    expect(view.card.header.getAttribute("aria-expanded")).toBe("false");
    view.card.header.click();
    view.update({ ...thinking, status: "done", output: "Final summary" }, vi.fn());
    expect(view.card.header.getAttribute("aria-expanded")).toBe("true");
  });
  it("disables an empty reasoning disclosure instead of inventing a summary or duration", () => {
    const view = new ToolCardView(document);
    view.update({ ...tool("think", "think"), title: "Review" }, vi.fn());
    expect(view.card.header.disabled).toBe(true);
    expect(view.card.header.textContent).not.toContain("for");
  });
});
