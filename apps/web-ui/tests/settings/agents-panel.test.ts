// @vitest-environment happy-dom
import { afterEach, describe, expect, it, vi } from "vitest";
import type {
  AgentRegistryHost,
  AgentRegistryListing,
} from "../../src/settings/agents/agent-registry.js";
import { AgentsPanel } from "../../src/settings/agents/agents-panel.js";
import { SettingsPage } from "../../src/settings/settings-page.js";
import { readAgentPreferences } from "../../src/stores/preferences/agent-preferences.js";

describe("AgentsPanel", () => {
  afterEach(() => localStorage.clear());

  it("describes each way of sending and offers Steer as unavailable", () => {
    const panel = new AgentsPanel(document);
    const items = () => [
      ...panel.element.querySelectorAll<HTMLButtonElement>(
        '[aria-label="New Messages"] [role="menuitemradio"]',
      ),
    ];
    expect(items().map((item) => item.disabled)).toEqual([true, false, false]);
    expect(items()[1]?.textContent).toContain("Send after the agent finishes");
    expect(panel.element.textContent).toContain("Execution and Approvals");
    expect(panel.element.querySelectorAll('[role="switch"]')).toHaveLength(1);
    items()[2]?.click();
    expect(readAgentPreferences(document).newMessages).toBe("Interrupt");
    panel.destroy();
  });

  it("jumps directly from ACP quick-setup presets in Agents to a pre-filtered External Agents catalog", async () => {
    const registryHost: AgentRegistryHost = {
      list: vi.fn(
        async (): Promise<AgentRegistryListing> => ({
          agents: [
            {
              id: "claude-acp",
              name: "Claude Code",
              version: "1.0.0",
              description: "Anthropic coding agent",
              repository: null,
              website: null,
              license: "MIT",
              licenseUrl: null,
              distribution: "npm",
              blocked: null,
            },
            {
              id: "codex-acp",
              name: "Codex",
              version: "1.0.0",
              description: "OpenAI coding agent",
              repository: null,
              website: null,
              license: "MIT",
              licenseUrl: null,
              distribution: "npm",
              blocked: null,
            },
          ],
          installed: [],
          origin: "network",
          refreshError: null,
        }),
      ),
      install: vi.fn(async () => null),
      uninstall: vi.fn(async () => {}),
    };

    const page = new SettingsPage(document, { agentRegistry: registryHost });
    document.body.append(page.element);
    page.showSection("agents");
    for (let i = 0; i < 10; i++) await Promise.resolve();

    const claudePreset = page.element.querySelector<HTMLButtonElement>('[data-preset="claude"]');
    expect(claudePreset?.textContent).toBe("Claude Code");
    claudePreset?.click();
    for (let i = 0; i < 10; i++) await Promise.resolve();

    const registrySearch = page.element.querySelector<HTMLInputElement>(
      ".hilo-registry-search input",
    );
    expect(registrySearch?.value).toBe("Claude");
    const cards = [...page.element.querySelectorAll<HTMLElement>(".hilo-registry-card")];
    expect(cards.map((c) => c.dataset.agent)).toEqual(["claude-acp"]);

    page.destroy();
  });

  it("lists installed ACP agents with 1-click Open and Configure actions when a registryHost is provided", async () => {
    let notifyChanged: (() => void) | undefined;
    const open = vi.fn(async () => undefined);
    const onOpenExternalAgents = vi.fn();
    const registryHost: AgentRegistryHost = {
      list: vi.fn(
        async (): Promise<AgentRegistryListing> => ({
          agents: [],
          installed: [
            {
              id: "codex-acp@1.2.0",
              agentId: "codex-acp",
              name: "Codex",
              version: "1.2.0",
              distribution: "npm",
            },
          ],
          origin: "saved",
          refreshError: null,
        }),
      ),
      install: vi.fn(async () => null),
      uninstall: vi.fn(async () => {}),
      open,
      onChanged: (listener) => {
        notifyChanged = listener;
        return () => {
          notifyChanged = undefined;
        };
      },
    };

    const panel = new AgentsPanel(document, { registryHost, onOpenExternalAgents });
    for (let i = 0; i < 10; i++) await Promise.resolve();

    expect(panel.element.textContent).toContain("1 ACP agent installed (Codex)");
    expect(panel.element.querySelector('[data-installed-agent="codex-acp"]')).not.toBeNull();

    panel.element.querySelector<HTMLButtonElement>('[aria-label="Open Codex"]')?.click();
    expect(open).toHaveBeenCalledWith("codex-acp");

    panel.element.querySelector<HTMLButtonElement>('[aria-label="Configure Codex"]')?.click();
    expect(onOpenExternalAgents).toHaveBeenCalledWith("Codex");

    notifyChanged?.();
    for (let i = 0; i < 10; i++) await Promise.resolve();
    expect(registryHost.list).toHaveBeenCalledTimes(2);

    panel.destroy();
    expect(notifyChanged).toBeUndefined();
  });
});
