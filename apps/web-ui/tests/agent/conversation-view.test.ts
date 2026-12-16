// @vitest-environment happy-dom
import { describe, expect, it, vi } from "vitest";
import { diffLines } from "../../src/agent/diff/diff.js";
import { AgentStore, type ToolCard } from "../../src/agent/store.js";
import { ToolCardView, diffView } from "../../src/agent/tools/tool-card-view.js";
import {
  isProposalEcho,
  toolPresentation,
  toolVariant,
} from "../../src/agent/tools/tool-presentation.js";
import { activityEntries } from "../../src/agent/views/activity-view.js";
import {
  ConversationView,
  conversationElements,
  planList,
} from "../../src/agent/views/conversation-view.js";

const makeTool = (patch: Partial<ToolCard> = {}): ToolCard => ({
  id: "tool",
  kind: "read",
  title: "Read file",
  status: "done",
  locations: [],
  ...patch,
});
const button = (label: string, click: () => void) => {
  const node = document.createElement("button");
  node.textContent = label;
  node.addEventListener("click", click);
  return node;
};
const actions = () => ({ openLocation: vi.fn(), answer: vi.fn() });

describe("tool card presentation", () => {
  it.each([
    ["read", "simple"],
    ["search", "simple"],
    ["fetch", "simple"],
    ["move", "simple"],
    ["execute", "command"],
    ["edit", "diff"],
    ["delete", "diff"],
    ["mcp:server", "simple"],
  ])("maps %s to the %s variant", (kind, variant) => expect(toolVariant(kind)).toBe(variant));
  it("uses lifecycle tenses and prefers the file target", () => {
    const tool = makeTool({
      kind: "edit",
      status: "running",
      locations: [{ path: "src/a.ts", line: 1 }],
    });
    // A file card names its file, not its folder.
    expect(toolPresentation(tool)).toMatchObject({ verb: "Editing", target: "a.ts" });
    expect(toolPresentation({ ...tool, status: "done" }).verb).toBe("Edited");
    expect(toolPresentation(makeTool({ kind: "__proto__" })).verb).toBe("Called");
  });
  it("opens a single read from its header and keeps multiple locations in the body", () => {
    const view = new ToolCardView(document);
    const open = vi.fn();
    const location = { path: "src/a.ts", line: 8 };
    const read = makeTool({ kind: "read", locations: [location] });
    const element = view.update(read, open);
    expect(view.card.header.disabled).toBe(false);
    expect(view.card.header.hasAttribute("aria-expanded")).toBe(false);
    expect(element.querySelector(".hilo-agent-card-chevron")?.hasAttribute("hidden")).toBe(true);
    expect(element.querySelector(".hilo-agent-location")).toBeNull();
    view.card.header.click();
    expect(open).toHaveBeenCalledWith(location.path, location.line);

    view.update({ ...read, locations: [location, { path: "src/b.ts", line: 3 }] }, open);
    expect(view.card.header.getAttribute("aria-expanded")).toBe("false");
    expect(element.querySelector(".hilo-agent-locations.is-inline")).toBeNull();
    view.card.header.click();
    expect(view.card.header.getAttribute("aria-expanded")).toBe("true");
    const [, second] = view.card.body.querySelectorAll<HTMLButtonElement>(".hilo-agent-location");
    second?.click();
    expect(open).toHaveBeenLastCalledWith("src/b.ts", 3);
    expect(open).toHaveBeenCalledTimes(2);
  });
  it("opens commands while they run, keeps failures open, preserves focus, scroll and manual disclosure", () => {
    const view = new ToolCardView(document);
    let tool = makeTool({
      kind: "execute",
      status: "running",
      command: "pnpm test",
      output: "first\nsecond",
    });
    const element = view.update(tool, vi.fn());
    document.body.append(element);
    expect(view.card.header.getAttribute("aria-expanded")).toBe("true");
    view.update({ ...tool, status: "done", exitCode: 0 }, vi.fn());
    expect(view.card.header.getAttribute("aria-expanded")).toBe("false");
    tool = { ...tool, status: "failed", exitCode: 2 };
    view.update(tool, vi.fn());
    expect(view.card.header.getAttribute("aria-expanded")).toBe("true");
    expect(element.textContent).toContain("Exit code 2");
    view.card.header.focus();
    view.card.header.click();
    view.update({ ...tool, output: "updated" }, vi.fn());
    expect(document.activeElement).toBe(view.card.header);
    expect(view.card.header.getAttribute("aria-expanded")).toBe("false");
    expect(view.card.body.parentElement?.parentElement?.inert).toBe(true);
    view.card.header.click();
    const output = element.querySelector(".hilo-agent-command-output") as HTMLElement;
    output.scrollTop = 24;
    view.update({ ...tool, output: "more" }, vi.fn());
    expect(element.querySelector(".hilo-agent-command-output")).toBe(output);
    expect(output.textContent).toBe("more");
    expect(output.scrollTop).toBe(24);
    view.update({ ...tool, status: "denied" }, vi.fn());
    expect(element.textContent).toContain("Stopped");
    element.remove();
  });
  it("renders safe key/value arguments and a short search list", () => {
    const view = new ToolCardView(document);
    const element = view.update(
      makeTool({
        kind: "mcp",
        title: "<script>bad()</script>",
        arguments: [["query", "<img src=x onerror=bad()>"]],
      }),
      vi.fn(),
    );
    expect(element.querySelector("dt")?.textContent).toBe("query");
    expect(element.querySelector("dd")?.textContent).toContain("<img");
    expect(element.querySelector("img, script")).toBeNull();
    view.update(makeTool({ kind: "search", output: "src/a.ts\nsrc/b.ts" }), vi.fn());
    expect(element.querySelector(".hilo-agent-list")?.textContent).toContain("src/b.ts");
  });
  it("renders read-only colored proposals with counters and accurate numbers after gaps", () => {
    const oldText = Array.from({ length: 20 }, (_, i) => `line ${i + 1}`).join("\n");
    const newText = oldText.replace("line 12", "changed\nadded");
    const edit = { id: "e", path: "src/a.ts", baseContentHash: "abc", oldText, newText };
    const view = new ToolCardView(document);
    const element = view.update(makeTool({ kind: "edit", edit }), vi.fn());
    expect(view.card.extra.textContent).toBe("+2−1");
    expect(element.textContent).toContain("proposal only");
    const removed = element.querySelector('[data-kind="-"]');
    expect(removed?.querySelector(".hilo-agent-line-number")?.textContent).toBe("12");
    expect(element.querySelector("[contenteditable]")).toBeNull();
    expect(diffView(document, diffLines("same", "same"), "a").textContent).toBe("No changes");
  });

  it("normalizes Claude Code, Codex, MCP, and custom fallback tools into a unified view-model", () => {
    // Claude Code Read with file_path + offset argument when ACP locations are absent
    const claudeRead = makeTool({
      kind: "other",
      title: "Read",
      status: "done",
      arguments: [
        ["file_path", "./src/ui/chat-scroll.ts"],
        ["offset", "42"],
      ],
    });
    expect(toolPresentation(claudeRead)).toMatchObject({
      kind: "read",
      category: "read",
      status: "completed",
      variant: "simple",
      verb: "Read",
      target: "src/ui/chat-scroll.ts",
      locations: [{ path: "src/ui/chat-scroll.ts", line: 42 }],
    });
    const openLocation = vi.fn();
    const readView = new ToolCardView(document);
    const readEl = readView.update(claudeRead, openLocation);
    expect(readEl.dataset.category).toBe("read");
    expect(readEl.dataset.unifiedStatus).toBe("completed");
    readView.card.header.click();
    expect(openLocation).toHaveBeenCalledWith("src/ui/chat-scroll.ts", 42);

    // Claude Code Bash preparing -> running
    const claudeBashPending = makeTool({
      kind: "other",
      title: "Bash",
      status: "running",
    });
    expect(toolPresentation(claudeBashPending)).toMatchObject({
      kind: "execute",
      category: "command",
      status: "running",
      variant: "command",
      verb: "Preparing command…",
      target: "",
    });

    // Codex shell / apply_patch / web_search
    const codexShell = makeTool({
      kind: "other",
      title: "exec_command",
      status: "done",
      command: "cargo clippy --workspace",
      description: "Check lints",
    });
    expect(toolPresentation(codexShell)).toMatchObject({
      kind: "execute",
      category: "command",
      status: "completed",
      variant: "command",
      verb: "Ran",
      target: "cargo clippy --workspace",
      detail: ["Check lints"],
    });

    const codexPatch = makeTool({
      kind: "other",
      title: "apply_patch",
      status: "done",
      diffs: [
        { path: "src/a.ts", oldText: "a", newText: "b" },
        { path: "src/b.ts", oldText: "c", newText: "d" },
      ],
      arguments: [["patch", "*** Begin Patch..."]],
    });
    expect(toolPresentation(codexPatch)).toMatchObject({
      kind: "edit",
      category: "edit",
      variant: "diff",
      verb: "Edited 2 files",
      target: "",
      arguments: [],
    });

    const codexWeb = makeTool({
      kind: "other",
      title: "web_search",
      status: "running",
      arguments: [
        ["query", "ResizeObserver overflow-anchor"],
        ["domains", "developer.mozilla.org"],
      ],
    });
    const webView = new ToolCardView(document);
    const webEl = webView.update(codexWeb, vi.fn());
    expect(webEl.dataset.category).toBe("web");
    expect(toolPresentation(codexWeb)).toMatchObject({
      kind: "fetch",
      category: "web",
      verb: "Fetching",
      target: "ResizeObserver overflow-anchor",
      arguments: [["domains", "developer.mozilla.org"]],
    });
    expect(webEl.querySelector("dt")?.textContent).toBe("domains");

    // MCP tools across naming conventions
    const mcpClaude = makeTool({
      kind: "other",
      title: "mcp__github__get_issue",
      status: "done",
      arguments: [["issue_number", "80"]],
    });
    const mcpCard = new ToolCardView(document);
    const mcpEl = mcpCard.update(mcpClaude, vi.fn());
    expect(mcpEl.dataset.category).toBe("mcp");
    expect(mcpEl.dataset.mcpServer).toBe("github");
    expect(toolPresentation(mcpClaude)).toMatchObject({
      category: "mcp",
      mcpServer: "github",
      verb: "Called",
      target: "github / get_issue",
    });
    expect(
      toolPresentation(makeTool({ kind: "mcp:linear", title: "list_issues", status: "running" })),
    ).toMatchObject({
      category: "mcp",
      mcpServer: "linear",
      verb: "Calling",
      target: "linear / list_issues",
    });
    expect(
      toolPresentation(makeTool({ kind: "other", title: "sentry/get_event", status: "done" })),
    ).toMatchObject({
      category: "mcp",
      mcpServer: "sentry",
      target: "sentry / get_event",
    });
    // Workspace relative paths must not be misclassified as MCP server/tool pairs
    expect(
      toolPresentation(makeTool({ kind: "other", title: "src/index.ts", status: "done" })).category,
    ).toBe("other");

    // Proposal echo suppression across MCP separator conventions
    const echo = makeTool({ kind: "other", title: "mcp__hilo__propose_edit", status: "done" });
    expect(isProposalEcho(echo)).toBe(true);
    expect(
      activityEntries([{ type: "tool", id: echo.id }], new Map([[echo.id, echo]])),
    ).toHaveLength(0);

    // Unknown custom ACP tool fallback
    const custom = makeTool({
      kind: "schema_validator",
      title: "Tool call",
      status: "failed",
      arguments: [["schema", "v2"]],
      output: "Validation failed on field `id`",
    });
    const fallbackView = new ToolCardView(document);
    const fallbackEl = fallbackView.update(custom, vi.fn());
    expect(fallbackEl.dataset.category).toBe("other");
    expect(fallbackEl.dataset.unifiedStatus).toBe("failed");
    expect(toolPresentation(custom)).toMatchObject({
      kind: "other",
      category: "other",
      status: "failed",
      verb: "Call",
      target: "schema_validator",
    });
    expect(fallbackEl.querySelector("dt")?.textContent).toBe("schema");
    expect(fallbackEl.querySelector(".hilo-agent-list")?.textContent).toContain(
      "Validation failed",
    );
  });
});

describe("conversation order", () => {
  const chunk = (text: string) => ({
    type: "update" as const,
    update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text } },
  });
  const toolCall = (id: string) => ({
    type: "update" as const,
    update: { sessionUpdate: "tool_call", toolCallId: id, kind: "execute", title: id },
  });
  it("keeps text and tools in the order they arrived, as separate messages", () => {
    const store = new AgentStore((callback) => callback());
    store.enqueue(chunk("First. "));
    store.enqueue(chunk("Still first."));
    store.enqueue(toolCall("one"));
    store.enqueue(chunk("Second."));
    store.enqueue(toolCall("two"));
    const state = store.getState();
    expect(state.messages.map((m) => m.text)).toEqual(["First. Still first.", "Second."]);
    expect(state.timeline.map((ref) => ref.type)).toEqual(["message", "tool", "message", "tool"]);
    // The finished answer's Copy / Retry row is not part of the order being checked.
    const shown = new ConversationView()
      .elements(document, state, button, actions())
      .filter((el) => !el.classList.contains("hilo-agent-response-actions"));
    expect(shown.map((el) => el.tagName)).toEqual(["ARTICLE", "ARTICLE", "ARTICLE", "ARTICLE"]);
    expect(shown[0]?.textContent).toBe("First. Still first.");
    expect(shown[2]?.textContent).toBe("Second.");
  });
  it("starts the numbering over when the session is reset", () => {
    const store = new AgentStore((callback) => callback());
    store.enqueue(chunk("a"));
    store.reset();
    store.enqueue(chunk("b"));
    expect(store.getState().timeline).toEqual([{ type: "message", id: "message-0" }]);
  });
});

describe("conversation extras", () => {
  it("retains tool DOM and focus while assistant messages stream", () => {
    const store = new AgentStore(() => {});
    const tool = makeTool({ kind: "execute", command: "ls" });
    const state = {
      ...store.getState(),
      tools: [tool],
      timeline: [{ type: "tool" as const, id: tool.id }],
    };
    const root = document.createElement("div");
    document.body.append(root);
    const view = new ConversationView();
    const callbacks = actions();
    view.render(root, state, button, callbacks);
    const header = root.querySelector("button") as HTMLButtonElement;
    header.click();
    header.focus();
    const withMessage = {
      ...state,
      messages: [{ id: "m", role: "assistant", text: "hello", html: ["<p>hello</p>"] }],
      timeline: [...state.timeline, { type: "message" as const, id: "m" }],
    };
    view.render(root, withMessage, button, callbacks);
    const article = root.querySelector("article[data-role='assistant']");
    view.render(
      root,
      { ...withMessage, messages: [{ id: "m", role: "assistant", text: "hello world", html: [] }] },
      button,
      callbacks,
    );
    expect(root.querySelector("article[data-role='assistant']")).toBe(article);
    expect(article?.textContent).toBe("hello world");
    expect(root.querySelector("button")).toBe(header);
    expect(document.activeElement).toBe(header);
    expect(header.getAttribute("aria-expanded")).toBe("true");
    view.render(root, store.getState(), button, callbacks);
    expect(root.children).toHaveLength(0);
    view.render(root, state, button, callbacks);
    expect(root.querySelector("button")?.getAttribute("aria-expanded")).toBe("false");
    root.remove();
  });
  it("opens thinking while streaming, folds a moment after it ends unless the user toggled", () => {
    vi.useFakeTimers();
    const store = new AgentStore(() => {});
    const state = store.getState();
    const thought = { id: "thought", text: "Checking the changes", startedAt: 0, running: true };
    const view = new ConversationView();
    const render = (running: boolean) =>
      view.elements(
        document,
        {
          ...state,
          thoughts: [{ ...thought, running, durationMs: 8000 }],
          timeline: [{ type: "thought", id: "thought" }],
        },
        button,
        actions(),
      )[0];
    const element = render(true);
    const header = element?.querySelector("button");
    expect(header?.getAttribute("aria-expanded")).toBe("true");
    render(false);
    expect(header?.textContent).toContain("Thought for 8s");
    // It stays open a moment so the last words can be read, then folds by itself.
    expect(header?.getAttribute("aria-expanded")).toBe("true");
    vi.advanceTimersByTime(1100);
    expect(header?.getAttribute("aria-expanded")).toBe("false");
    header?.click();
    render(false);
    expect(header?.getAttribute("aria-expanded")).toBe("true");
    view.dispose();
    vi.useRealTimers();
  });
  it("keeps completed reasoning paragraphs in place while the last paragraph streams", () => {
    const state = new AgentStore(() => {}).getState();
    const view = new ConversationView(null);
    const render = (text: string, running: boolean) =>
      view.elements(
        document,
        {
          ...state,
          thoughts: [{ id: "thought", text, running, startedAt: 0 }],
          timeline: [{ type: "thought", id: "thought" }],
        },
        button,
        actions(),
      )[0];
    try {
      const card = render("First paragraph\n\nChecking", true);
      const first = card?.querySelector("p");
      expect(first?.textContent).toBe("First paragraph");
      render("First paragraph\n\nChecking the implementation", true);
      expect(card?.querySelector("p")).toBe(first);
      render("First paragraph\n\nChecking the implementation", false);
      expect(card?.querySelector("p")).toBe(first);
    } finally {
      view.dispose();
    }
  });
  it("preserves permission disclosure and action focus while other content streams", () => {
    const store = new AgentStore(() => {});
    const state = { ...store.getState(), permissions: [{ id: "p", reason: "Review" }] };
    const root = document.createElement("div");
    document.body.append(root);
    const view = new ConversationView();
    view.render(root, state, button, actions());
    const header = root.querySelector(".hilo-agent-card-header") as HTMLButtonElement;
    const allow = root.querySelector(".hilo-agent-permission-actions button") as HTMLButtonElement;
    allow.focus();
    view.render(
      root,
      {
        ...state,
        messages: [{ id: "m", role: "assistant", text: "x", html: ["<p>x</p>"] }],
        timeline: [{ type: "message", id: "m" }],
      },
      button,
      actions(),
    );
    expect(document.activeElement).toBe(allow);
    header.click();
    view.render(root, state, button, actions());
    expect(header.getAttribute("aria-expanded")).toBe("false");
    root.remove();
  });
  it("shows textual plan states and routes permission choices", () => {
    const list = planList(document, [
      { content: "Design", status: "completed" },
      { content: "Build", status: "in_progress" },
      { content: "Test", status: "pending" },
    ]);
    expect(list.querySelector('[aria-current="step"]')?.textContent).toContain("In progress");
    expect(list.textContent).toContain("Completed");
    expect(list.textContent).toContain("Pending");
    const store = new AgentStore(() => {});
    const callbacks = actions();
    const [permission] = conversationElements(
      document,
      { ...store.getState(), permissions: [{ id: "p", reason: "Review this call" }] },
      button,
      callbacks,
    );
    expect(permission?.dataset.status).toBe("pending");
    const choices = permission?.querySelectorAll<HTMLButtonElement>(
      ".hilo-agent-permission-actions button",
    );
    choices?.[0]?.click();
    choices?.[1]?.click();
    expect(callbacks.answer.mock.calls).toEqual([
      ["p", true],
      ["p", false],
    ]);
  });
});

describe("turn summary and permissions", () => {
  const edit = (id: string, path: string, newText: string): ToolCard =>
    makeTool({
      id,
      kind: "edit",
      locations: [{ path, line: 1 }],
      edit: { id, path, baseContentHash: "h", oldText: "a", newText },
    });
  const stateOf = (tools: ToolCard[], patch: object = {}) => ({
    ...new AgentStore(() => {}).getState(),
    tools,
    timeline: tools.map((tool) => ({ type: "tool" as const, id: tool.id })),
    ...patch,
  });
  it("ends a turn that edited several files with a summary, but not while it runs", () => {
    const tools = [
      edit("e1", "src/a.ts", "a\nb"),
      edit("e2", "src/b.ts", "x"),
      edit("e3", "src/a.ts", "a\nb\nc"),
    ];
    const view = new ConversationView();
    const running = view.elements(document, stateOf(tools, { busy: true }), button, actions());
    expect(running.some((el) => el.classList.contains("hilo-agent-changes"))).toBe(false);
    const done = view.elements(document, stateOf(tools, { busy: false }), button, actions());
    const summary = done.at(-1) as HTMLElement;
    expect(summary.classList.contains("hilo-agent-changes")).toBe(true);
    expect(summary.textContent).toContain("2 files changed");
    expect(summary.querySelectorAll(".hilo-agent-change-file")).toHaveLength(2);
    const open = actions();
    const again = new ConversationView().elements(document, stateOf(tools), button, open);
    const last = again.at(-1);
    const file = last?.querySelector<HTMLButtonElement>(".hilo-agent-change-file");
    expect(file?.getAttribute("aria-expanded")).toBe("false");
    file?.click();
    expect(file?.getAttribute("aria-expanded")).toBe("true");
    expect(last?.querySelector(".hilo-agent-diff")?.textContent).toContain("c");
    expect(
      [...(last?.querySelectorAll('[data-kind="+"] .hilo-agent-line-number') ?? [])].map(
        (entry) => entry.textContent,
      ),
    ).toEqual(["", "2", "", "3"]);
    expect(open.openLocation).not.toHaveBeenCalled();
    last?.querySelector<HTMLButtonElement>(".hilo-agent-change-open")?.click();
    expect(open.openLocation).toHaveBeenCalledWith("src/a.ts", 1);
    file?.click();
    expect(last?.querySelector(".hilo-agent-diff")).toBeNull();
  });
  it("reveals unchanged lines with both revision numbers in the summary diff", () => {
    const oldText = Array.from({ length: 15 }, (_, index) => `line ${index + 1}`).join("\n");
    const newText = oldText.replace("line 15", "last line");
    const preview = diffView(
      document,
      diffLines(oldText, newText),
      "a.ts",
      { oldText, newText },
      true,
    );
    const gap = preview.querySelector<HTMLButtonElement>("button.hilo-agent-diff-gap");
    expect(gap?.getAttribute("aria-expanded")).toBe("false");
    gap?.click();
    expect(gap?.getAttribute("aria-expanded")).toBe("true");
    const revealed = preview.querySelectorAll(".hilo-agent-diff-line")[1];
    expect(
      [...(revealed?.querySelectorAll(".hilo-agent-line-number") ?? [])].map(
        (cell) => cell.textContent,
      ),
    ).toEqual(["1", "1"]);
    expect(revealed?.textContent).toContain("line 1");
    gap?.click();
    expect(gap?.getAttribute("aria-expanded")).toBe("false");
  });

  it("includes a single proposed file in the changes summary", () => {
    const shown = new ConversationView().elements(
      document,
      stateOf([edit("e1", "src/a.ts", "b")]),
      button,
      actions(),
    );
    expect(shown.at(-1)?.textContent).toContain("1 file changed");
    expect(shown.at(-1)?.querySelectorAll(".hilo-agent-change-file")).toHaveLength(1);
  });
  it("draws a permission right under the tool that waits for it", () => {
    const waiting = makeTool({ id: "run", kind: "execute", status: "pending", command: "ls" });
    const later = makeTool({ id: "later", kind: "execute", status: "done", command: "pwd" });
    const state = stateOf([waiting, later], { permissions: [{ id: "p", reason: "Run ls" }] });
    const shown = new ConversationView().elements(document, state, button, actions());
    expect(shown[1]?.classList.contains("hilo-agent-permission")).toBe(true);
    expect(shown[1]?.hasAttribute("data-attached")).toBe(true);
    const alone = new ConversationView().elements(
      document,
      stateOf([later], { permissions: [{ id: "p", reason: "x" }] }),
      button,
      actions(),
    );
    expect(alone.at(-1)?.hasAttribute("data-attached")).toBe(false);
  });
});
