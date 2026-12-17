// @vitest-environment happy-dom
import { describe, expect, it } from "vitest";
import {
  sessionIcon,
  sessionStatusDot,
  sessionTitle,
} from "../../../src/cockpit/panels/session-presentation.js";
import { AGENT_ICONS } from "../../../src/settings/agents/agent-icons.js";
import type { CockpitTerminalSession } from "../../../src/stores/index.js";

const terminal = (overrides: Partial<CockpitTerminalSession> = {}): CockpitTerminalSession => ({
  kind: "terminal",
  chatId: "t1",
  title: "Terminal",
  validationState: "UnchangedBlue",
  ...overrides,
});

describe("a terminal with a recognized agent CLI typed into it", () => {
  it("shows the plain terminal icon and no dot by default", () => {
    const chat = terminal();
    expect(sessionIcon(chat)).toContain("hilo-terminal-icon");
    expect(sessionStatusDot(chat)).toBeNull();
  });

  it("swaps to the agent's mark and a running spinner while it looks busy", () => {
    const busy = terminal({ detectedAgentId: "codex", detectedAgentBusy: true });
    expect(sessionIcon(busy)).not.toContain("hilo-terminal-icon");
    expect(sessionStatusDot(busy)).toBe("running");
  });

  it("keeps the agent's mark but no dot once it's idle at its own prompt", () => {
    const idle = terminal({ detectedAgentId: "codex", detectedAgentBusy: false });
    expect(sessionIcon(idle)).not.toContain("hilo-terminal-icon");
    expect(sessionStatusDot(idle)).toBeNull();
  });

  it("shows the done mark once its turn finished and the session hasn't been looked at", () => {
    const finished = terminal({
      detectedAgentId: "codex",
      detectedAgentBusy: false,
      detectedAgentFinished: true,
    });
    expect(sessionStatusDot(finished)).toBe("done");
  });

  it("shows Antigravity's mark, default name, and OSC 7501 conversation title for agy", () => {
    const startup = terminal({
      title: "Terminal 4",
      detectedAgentId: "agy",
      detectedAgentBusy: false,
    });
    expect(sessionIcon(startup)).toContain("hilo-registry-mark");
    expect(AGENT_ICONS["antigravity-acp"]).toBeDefined();
    expect(sessionTitle(startup)).toBe("Antigravity");
    expect(sessionStatusDot(startup)).toBeNull();

    const active = terminal({
      title: "Terminal 4",
      detectedAgentId: "agy",
      detectedAgentBusy: true,
      detectedAgentTitle: "Añade soporte de Antigravity",
    });
    expect(sessionTitle(active)).toBe("Añade soporte de Antigravity");
    expect(sessionStatusDot(active)).toBe("running");
  });

  it("falls back to the terminal icon for an unrecognized detected id", () => {
    const unknown = terminal({ detectedAgentId: "some-other-cli", detectedAgentBusy: true });
    expect(sessionIcon(unknown)).toContain("hilo-terminal-icon");
  });

  it("still reports an exited shell when no agent was ever detected", () => {
    expect(sessionStatusDot(terminal({ running: false }))).toBe("exited");
  });
});
