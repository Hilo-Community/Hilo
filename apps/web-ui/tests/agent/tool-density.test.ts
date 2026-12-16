// @vitest-environment happy-dom
import { afterEach, describe, expect, it } from "vitest";
import { AgentStore } from "../../src/agent/store.js";
import { parseTranscript, serializeTranscript } from "../../src/agent/transcript/transcript.js";
import { ConversationView } from "../../src/agent/views/conversation-view.js";

function turn() {
  const store = new AgentStore(() => undefined);
  const call = (id: string, kind: string, title: string) => ({
    type: "update" as const,
    update: {
      sessionUpdate: "tool_call",
      toolCallId: id,
      kind,
      title,
      status: "completed",
      content: [{ type: "diff", path: `${id}.ts`, oldText: "a", newText: "b" }],
    },
  });
  store.enqueue(call("math", "edit", "Edit math.ts"));
  store.enqueue(call("readme", "edit", "Edit README.md"));
  store.enqueue(call("tests", "execute", "npm test"));
  store.flush();
  return store.getState();
}

function draw(density: string) {
  document.documentElement.dataset.toolDensity = density;
  const root = document.createElement("div");
  new ConversationView(null).render(root, turn(), () => document.createElement("button"), {
    openLocation: () => {},
    answer: () => {},
  });
  return {
    root,
    groups: root.querySelectorAll(".hilo-agent-work"),
    tools: [...root.querySelectorAll<HTMLElement>(".hilo-agent-tool")],
  };
}

describe("tool call density", () => {
  afterEach(() => delete document.documentElement.dataset.toolDensity);

  it("compact folds the whole stretch of work, edits included, into one line", () => {
    const { groups, tools } = draw("compact");
    expect(groups).toHaveLength(1);
    expect((groups[0] as HTMLElement).dataset.open).toBe("false");
    expect(tools.every((tool) => tool.closest(".hilo-agent-work"))).toBe(true);
  });

  it("normal lists one folded line per step", () => {
    const { groups, tools } = draw("normal");
    expect(groups).toHaveLength(0);
    expect(tools.map((tool) => tool.dataset.open)).toEqual(["false", "false", "false"]);
  });

  it.each(["compact", "normal", "detailed"])(
    "keeps ACP call identity and uses the same search row in %s",
    (density) => {
      document.documentElement.dataset.toolDensity = density;
      const store = new AgentStore(() => undefined);
      const root = document.createElement("div");
      const view = new ConversationView(null);
      const send = (id: string, fields: Record<string, unknown>, update = false) => {
        store.enqueue({
          type: "update",
          update: {
            sessionUpdate: update ? "tool_call_update" : "tool_call",
            toolCallId: id,
            ...fields,
          },
        });
        store.flush();
      };
      const render = (source = store, busy = true) =>
        view.render(root, { ...source.getState(), busy }, () => document.createElement("button"), {
          openLocation: () => {},
          answer: () => {},
        });
      const cards = () => [...root.querySelectorAll<HTMLElement>(".hilo-agent-tool")];
      const row = (card: HTMLElement | undefined) => [
        card?.dataset.kind,
        card?.querySelector(".hilo-agent-card-verb")?.textContent,
        card?.querySelector(".hilo-agent-card-target")?.textContent,
      ];

      try {
        send("glob", { kind: "read", title: "Finding files matching *", status: "in_progress" });
        send("structured", {
          kind: "search",
          title: "Look in the workspace",
          status: "in_progress",
          rawInput: { pattern: "*" },
          locations: [{ path: "src/app.ts" }],
        });
        send("same-title", {
          kind: "read",
          title: "Finding files matching *",
          status: "completed",
        });
        send("glob", { title: null, status: null, locations: null }, true);
        store.enqueue({ type: "message", role: "assistant", text: "Still looking." });
        store.flush();
        render();
        const [copilot, structured] = cards();
        expect(row(copilot)).toEqual(["search", "Searching", "*"]);
        expect(row(structured)).toEqual(row(copilot));
        expect(root.querySelector(".hilo-agent-live")?.getAttribute("data-phase")).toBe(
          "exploring",
        );

        send("glob", { title: "Files found", status: "completed", rawOutput: "src/app.ts" }, true);
        send("structured", { status: "completed", rawOutput: "src/app.ts" }, true);
        render(store, false);
        expect(cards()).toHaveLength(3);
        expect(cards()[0]).toBe(copilot);
        expect(cards()[1]).toBe(structured);
        expect(row(copilot)).toEqual(["search", "Searched", "*"]);
        expect(row(structured)).toEqual(row(copilot));
        expect(copilot?.querySelector(".hilo-agent-list")?.textContent).toBe("src/app.ts");

        const snapshot = parseTranscript(
          serializeTranscript(store.getState(), "copilot") ?? "",
          "copilot",
        );
        if (!snapshot) throw new Error("Missing transcript");
        const restored = new AgentStore(() => undefined);
        restored.restore(snapshot);
        render(restored, false);
        expect(cards().map(row)).toEqual(Array.from({ length: 3 }, () => row(copilot)));

        restored.reconnect();
        restored.enqueue({
          type: "update",
          update: {
            sessionUpdate: "tool_call",
            toolCallId: "glob",
            kind: "search",
            title: "Again",
          },
        });
        restored.flush();
        render(restored);
        expect(cards()).toHaveLength(4);
        expect(cards()[0]).toBe(copilot);
        expect(cards()[3]).not.toBe(copilot);
      } finally {
        view.dispose();
      }
    },
  );

  it("detailed opens every step", () => {
    const { groups, tools } = draw("detailed");
    expect(groups).toHaveLength(0);
    expect(tools.map((tool) => tool.dataset.open)).toEqual(["true", "true", "true"]);
  });
});
