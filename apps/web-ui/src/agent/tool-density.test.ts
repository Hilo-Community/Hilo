// @vitest-environment happy-dom
import { afterEach, describe, expect, it } from "vitest";
import { ConversationView } from "./conversation-view.js";
import { AgentStore } from "./store.js";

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

  it("detailed opens every step", () => {
    const { groups, tools } = draw("detailed");
    expect(groups).toHaveLength(0);
    expect(tools.map((tool) => tool.dataset.open)).toEqual(["true", "true", "true"]);
  });
});
