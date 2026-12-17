import { describe, expect, it } from "vitest";
import { AgentStore } from "../../src/agent/store.js";
import {
  TOOL_DETAILS_BUDGET,
  TOOL_INPUT_LIMIT,
  TOOL_OUTPUT_LIMIT,
  detailsSize,
  toolDetails,
} from "../../src/agent/tools/tool-details.js";

const event = (update: Record<string, unknown>) => ({
  type: "update" as const,
  update: { sessionUpdate: "tool_call_update", toolCallId: "cmd", ...update },
});
describe("bounded tool previews", () => {
  it("keeps commands, text output and real exit codes across partial updates", () => {
    const store = new AgentStore(() => {});
    store.enqueue(
      event({
        kind: "execute",
        rawInput: { command: "pnpm test", cwd: "src" },
        status: "in_progress",
      }),
    );
    store.enqueue(
      event({
        content: [{ type: "content", content: { type: "text", text: "passed" } }],
        rawOutput: { exitStatus: { exitCode: 0 } },
        status: "completed",
      }),
    );
    store.flush();
    expect(store.getState().tools[0]).toMatchObject({
      command: "pnpm test",
      output: "passed",
      exitCode: 0,
      status: "done",
    });
    store.enqueue(
      event({
        content: [{ type: "content", content: { type: "text", text: "replacement snapshot" } }],
      }),
    );
    store.flush();
    expect(store.getState().tools[0]?.output).toBe("replacement snapshot");
  });
  it("clips huge fields before retaining them and excludes binary and nested payloads", () => {
    const huge = "x".repeat(3 * 1024 * 1024);
    const details = toolDetails({
      rawInput: { command: huge, nested: { secret: huge } },
      content: [
        { type: "content", content: { type: "image", data: huge } },
        { type: "content", content: { type: "text", text: huge } },
      ],
    });
    expect(details.command).toHaveLength(TOOL_INPUT_LIMIT);
    expect(details.output).toHaveLength(TOOL_OUTPUT_LIMIT);
    expect(details.arguments?.map(([key]) => key)).toEqual(["command"]);
    expect(details.truncated).toBe(true);
  });
  it("bounds previews across tools and does not charge repeated snapshots to the session budget", () => {
    const store = new AgentStore(() => {});
    const huge = "x".repeat(3 * 1024 * 1024);
    for (let i = 0; i < 180; i++) {
      store.enqueue(
        event({
          kind: "execute",
          toolCallId: String(i % 20),
          rawOutput: { output: huge, exitCode: 0 },
          status: "completed",
        }),
      );
      store.flush();
    }
    expect(store.getState().error).toBe("");
    expect(
      store.getState().tools.reduce((sum, tool) => sum + detailsSize(tool), 0),
    ).toBeLessThanOrEqual(TOOL_DETAILS_BUDGET);
    expect(store.getState().tools.every((tool) => tool.status === "done")).toBe(true);
    expect(store.getState().tools.some((tool) => tool.truncated)).toBe(true);
    store.reset();
    store.enqueue(event({ rawOutput: { output: huge } }));
    store.flush();
    expect(store.getState().tools[0]?.output).toHaveLength(TOOL_OUTPUT_LIMIT);
  });
  it("tracks thought duration and completes it when the assistant replies", () => {
    let now = 0;
    const store = new AgentStore(
      () => {},
      () => now,
    );
    store.enqueue(
      event({ sessionUpdate: "agent_thought_chunk", content: { type: "text", text: "Checking " } }),
    );
    store.flush();
    now = 8000;
    store.enqueue(
      event({ sessionUpdate: "agent_thought_chunk", content: { type: "text", text: "the code" } }),
    );
    store.enqueue(
      event({ sessionUpdate: "agent_message_chunk", content: { type: "text", text: "Done" } }),
    );
    store.flush();
    expect(store.getState().thoughts[0]).toMatchObject({
      text: "Checking the code",
      running: false,
      durationMs: 8000,
    });
  });

  it("normalizes Codex shell argv arrays, justifications, snake_case exit codes, and ANSI output", () => {
    const details = toolDetails({
      rawInput: {
        command: ["bash", "-lc", "cargo test --workspace"],
        justification: "Run the workspace test suite",
      },
      rawOutput: {
        stdout: "\u001b[31merror[E0308]\u001b[0m: mismatched types\n",
        exit_code: 101,
      },
    });
    expect(details).toMatchObject({
      command: "cargo test --workspace",
      description: "Run the workspace test suite",
      output: "error[E0308]: mismatched types\n",
      exitCode: 101,
    });
  });

  it("synthesizes worktree-safe diffs from Codex apply_patch and unified git patches", () => {
    const patch = [
      "*** Begin Patch",
      "*** Update File: ./src/app.ts",
      "@@ -1,3 +1,3 @@",
      " const a = 1;",
      "-const b = 2;",
      "+const b = 3;",
      " export { a, b };",
      "*** Add File: src/added.ts",
      "+export const added = true;",
      "*** Delete File: src/removed.ts",
      "-export const removed = true;",
      "*** Update File: ../outside.ts",
      "@@",
      "-secret",
      "+leaked",
      "*** End Patch",
    ].join("\n");
    const details = toolDetails({ rawInput: { patch } });
    expect(details.diffs).toEqual([
      {
        path: "src/app.ts",
        oldText: "const a = 1;\nconst b = 2;\nexport { a, b };",
        newText: "const a = 1;\nconst b = 3;\nexport { a, b };",
      },
      {
        path: "src/added.ts",
        oldText: "",
        newText: "export const added = true;",
      },
      {
        path: "src/removed.ts",
        oldText: "export const removed = true;",
        newText: "",
      },
    ]);

    const gitDiff = [
      "diff --git a/src/lib.ts b/src/lib.ts",
      "--- a/src/lib.ts",
      "+++ b/src/lib.ts",
      "@@ -1,2 +1,2 @@",
      "-export const oldVal = 1;",
      "+export const newVal = 2;",
      " export const keep = true;",
    ].join("\n");
    expect(toolDetails({ rawInput: { diff: gitDiff } }).diffs).toEqual([
      {
        path: "src/lib.ts",
        oldText: "export const oldVal = 1;\nexport const keep = true;",
        newText: "export const newVal = 2;\nexport const keep = true;",
      },
    ]);
  });

  it("synthesizes diffs from Claude Code Edit, MultiEdit, and Write inputs", () => {
    expect(
      toolDetails({
        rawInput: {
          file_path: "./src/view.ts",
          old_string: "const open = false;",
          new_string: "const open = true;",
        },
      }).diffs,
    ).toEqual([
      {
        path: "src/view.ts",
        oldText: "const open = false;",
        newText: "const open = true;",
      },
    ]);

    expect(
      toolDetails({
        rawInput: {
          file_path: "src/view.ts",
          edits: [
            { old_string: "a = 1", new_string: "a = 2" },
            { old_string: "b = 1", new_string: "b = 2" },
          ],
        },
      }).diffs,
    ).toHaveLength(2);

    expect(
      toolDetails({
        title: "Write",
        rawInput: {
          file_path: "src/new-file.ts",
          content: "export const ready = true;\n",
        },
      }).diffs,
    ).toEqual([
      {
        path: "src/new-file.ts",
        oldText: "",
        newText: "export const ready = true;\n",
      },
    ]);
  });

  it("parses JSON-string inputs and MCP CallToolResult content arrays", () => {
    const details = toolDetails({
      rawInput: JSON.stringify({ query: "scroll jitter", limit: 5 }),
      rawOutput: {
        content: [
          { type: "text", text: "Issue #78" },
          { type: "text", text: "Issue #80" },
        ],
      },
    });
    expect(details.arguments).toEqual([
      ["query", "scroll jitter"],
      ["limit", "5"],
    ]);
    expect(details.output).toBe("Issue #78\nIssue #80");
  });
});
