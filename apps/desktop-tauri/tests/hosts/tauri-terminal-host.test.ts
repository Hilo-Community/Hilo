import type { TerminalAgentStatus } from "@hilo/web-ui";
import { describe, expect, it } from "vitest";
import {
  type AgentStatusChannel,
  type RawChannel,
  createTauriTerminalHost,
} from "../../src/hosts/tauri-terminal-host.js";

describe("terminal over a Tauri channel", () => {
  it("opens with the size, streams raw frames, and reports an empty frame as the exit", async () => {
    const calls: Array<[string, Record<string, unknown> | undefined]> = [];
    let channel: RawChannel | null = null;
    let agentStatusChannel: AgentStatusChannel | null = null;
    const host = createTauriTerminalHost(
      async <T>(command: string, args?: Record<string, unknown>) => {
        calls.push([command, args]);
        return (command === "terminal_open_command" ? 7 : undefined) as T;
      },
      () => {
        channel = { onmessage: () => undefined };
        return channel;
      },
      () => {
        agentStatusChannel = { onmessage: () => undefined };
        return agentStatusChannel;
      },
    );
    const output: string[] = [];
    let exits = 0;
    const agentStatuses: TerminalAgentStatus[] = [];
    const handle = await host.open(
      { cols: 90, rows: 20 },
      (bytes) => output.push(new TextDecoder().decode(bytes)),
      () => {
        exits += 1;
      },
      (status) => agentStatuses.push(status),
    );
    expect(calls[0]).toEqual([
      "terminal_open_command",
      { cols: 90, rows: 20, output: channel, agentStatus: agentStatusChannel },
    ]);

    const status = {
      agentId: "codex",
      busy: true,
      title: "Revisar el editor",
    };
    (agentStatusChannel as unknown as AgentStatusChannel).onmessage(status);
    expect(agentStatuses).toEqual([status]);

    const send = (text: string) =>
      (channel as unknown as RawChannel).onmessage(
        new TextEncoder().encode(text).buffer as ArrayBuffer,
      );
    send("hello ");
    send("world");
    send("");
    send("");
    (agentStatusChannel as unknown as AgentStatusChannel).onmessage(status);
    expect(output).toEqual(["hello ", "world"]);
    expect(exits).toBe(1);
    expect(agentStatuses).toEqual([status]);

    handle.write("ls\r");
    handle.resize(100, 40);
    await handle.reviewPatch?.("git patch");
    handle.close();
    expect(calls.slice(1)).toEqual([
      ["terminal_write_command", { id: 7, data: "ls\r" }],
      ["terminal_resize_command", { id: 7, cols: 100, rows: 40 }],
      ["terminal_review_patch_command", { id: 7, patch: "git patch" }],
      ["terminal_close_command", { id: 7 }],
    ]);
  });
});
