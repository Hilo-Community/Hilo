import { agentMark } from "../../settings/agents/agent-marks.js";
import type { CockpitChatTab } from "../../stores/index.js";
import { CODEX_ICON, TERMINAL_ICON } from "./panel-icons.js";

/**
 * The agent-registry id (as `AGENT_ICONS` in `settings/agent-icons.ts` keys it) for an executable
 * name the Rust side detects running inside a plain terminal. Extend alongside
 * `host-core`'s `known_agent_binary`.
 */
const DETECTED_AGENTS = new Map([
  ["codex", { registryId: "codex-acp", name: "Codex" }],
  ["claude", { registryId: "claude-acp", name: "Claude Code" }],
  ["agy", { registryId: "antigravity-acp", name: "Antigravity" }],
]);

/** A terminal's automatic label follows the foreground agent until the shell returns. */
export function sessionTitle(session: CockpitChatTab): string {
  if (
    session.kind === "terminal" &&
    session.detectedAgentId &&
    /^Terminal(?: \d+)?$/.test(session.title)
  ) {
    return (
      session.detectedAgentTitle ??
      DETECTED_AGENTS.get(session.detectedAgentId)?.name ??
      session.title
    );
  }
  return session.title;
}

/** Session identity is independent of a shell name or an agent's display title. */
export function sessionIcon(session: CockpitChatTab): string | null {
  if (session.kind === "terminal") {
    const agent = session.detectedAgentId
      ? DETECTED_AGENTS.get(session.detectedAgentId)
      : undefined;
    return agent ? agentMark(document, agent.registryId, agent.name).outerHTML : TERMINAL_ICON;
  }
  if (session.agentId)
    return agentMark(document, session.agentId, session.agentName ?? session.title).outerHTML;
  return session.modelName === "Codex" ? CODEX_ICON : null;
}

/**
 * The small status mark shown at the icon's corner: a spinner while an agent's turn is running
 * (an `AgentStore` turn, or a detected agent CLI that looks busy), a pending permission, a
 * just-finished turn, an error, or a terminal's exited shell. `null` means nothing to show.
 */
export function sessionStatusDot(
  session: CockpitChatTab,
): "running" | "waiting" | "done" | "error" | "exited" | null {
  if (session.kind === "terminal") {
    if (session.detectedAgentId) {
      if (session.detectedAgentBusy) return "running";
      return session.detectedAgentFinished ? "done" : null;
    }
    return session.running === false ? "exited" : null;
  }
  return session.statusBadge ?? null;
}
