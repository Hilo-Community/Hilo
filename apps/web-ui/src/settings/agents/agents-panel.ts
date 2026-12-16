import { redactDiagnosticText } from "../../agent/tools/diagnostics.js";
import {
  type AgentPreferences,
  NEW_MESSAGE_MODES,
  type NewMessageMode,
  readAgentPreferences,
  saveAgentPreferences,
} from "../../stores/preferences/agent-preferences.js";
import { Picker, card, row, toggle } from "../controls.js";
import type { AgentRegistryHost, InstalledAgent } from "./agent-registry.js";

type MenuChoice = NewMessageMode | "Steer";

export interface AgentsPanelOptions {
  /** Optional registry host to display live installed ACP agent counts and 1-click launch. */
  readonly registryHost?: AgentRegistryHost;
  /** Optional navigation callback when opening External Agents from a quick-setup preset. */
  readonly onOpenExternalAgents?: (presetQuery?: string) => void;
}

const SUPPORTED_ACP_PRESETS = [
  { id: "claude", label: "Claude Code", query: "Claude" },
  { id: "codex", label: "Codex", query: "Codex" },
  { id: "copilot", label: "GitHub Copilot", query: "Copilot" },
] as const;

/** How the agent conversation takes what is typed into it, plus ACP quick setup & overview. */
export class AgentsPanel {
  readonly element: HTMLElement;
  private readonly picker: Picker<MenuChoice>;
  private readonly queuePicker: Picker<"Steer" | "Interrupt">;
  private stopRegistryWatch: (() => void) | undefined;
  private disposed = false;

  constructor(doc: Document, options?: AgentsPanelOptions) {
    let state = readAgentPreferences(doc);
    const save = (change: Partial<AgentPreferences>) => {
      state = { ...state, ...change };
      saveAgentPreferences(doc, state);
    };
    this.element = doc.createElement("section");
    this.element.className = "hilo-general";
    this.element.setAttribute("aria-label", "Agents");
    const title = doc.createElement("h2");
    title.textContent = "Agents";
    const heading = doc.createElement("h3");
    heading.textContent = "Conversation";
    this.picker = new Picker<MenuChoice>(doc, {
      label: "New Messages",
      labelId: "hilo-general-new-messages-label",
      values: ["Steer", ...NEW_MESSAGE_MODES],
      descriptions: {
        // The Host refuses a second prompt while one runs (acp/session/mod.rs).
        Steer: "Not available: a running turn takes no new message",
        Queue: "Send after the agent finishes",
        Interrupt: "Stop the agent and send the message",
      },
      disabled: ["Steer"],
      current: state.newMessages,
      checkAtEnd: true,
      onChoose: (choice) => {
        if (choice !== "Steer") save({ newMessages: choice });
      },
    });
    // One way only for now, shown with the one that is not there yet.
    this.queuePicker = new Picker<"Steer" | "Interrupt">(doc, {
      label: "Manually Sent Messages from Queue",
      labelId: "hilo-general-queued-send-label",
      values: ["Steer", "Interrupt"],
      current: "Interrupt",
      checkAtEnd: true,
      descriptions: {
        Steer: "Not available: a running turn takes no new message",
        Interrupt: "Stop the agent and send the message",
      },
      disabled: ["Steer"],
      onChoose: () => {},
    });
    // Facts about agents in the chat panel, not switches: the Host enforces them
    // (crates/judge-orchestrator/src/acp/README.md and commands/agent/session_start.rs).
    const executionHeading = doc.createElement("h3");
    executionHeading.textContent = "Execution and Approvals";
    const execution = card(
      doc,
      ...(
        [
          [
            "sandbox",
            "Sandbox",
            "Chat agents run in a read-only sandbox on a separate copy of the project. Without a sandbox they do not start.",
          ],
          [
            "writes",
            "File Changes",
            "A file an agent writes through Hilo becomes a proposal. Nothing changes until you accept it.",
          ],
          [
            "commands",
            "Commands",
            "A command run through Hilo asks for your approval first, for that exact call.",
          ],
          [
            "reads",
            "File Access",
            "Agents read the project through Hilo; paths outside it are refused.",
          ],
          [
            "network",
            "Network",
            "Off, or only through Hilo's local proxy to the hosts the agent's account needs.",
          ],
          [
            "environment",
            "Environment",
            "Your environment variables and home folder are not passed to agents.",
          ],
        ] as const
      ).map(([id, name, about]) => row(doc, `exec-${id}`, name, about)),
    );
    const openExternalAgents = (presetQuery?: string) => {
      if (options?.onOpenExternalAgents) {
        options.onOpenExternalAgents(presetQuery);
        return;
      }
      const page = this.element.closest(".hilo-settings-page");
      const navButton = [
        ...(page?.querySelectorAll<HTMLButtonElement>(".hilo-settings-categories button") ?? []),
      ].find((btn) => btn.textContent === "External Agents");
      navButton?.click();
      const searchInput = page?.querySelector<HTMLInputElement>(".hilo-registry-search input");
      if (searchInput) {
        searchInput.value = presetQuery ?? "";
        searchInput.dispatchEvent(new Event("input", { bubbles: true }));
        searchInput.focus({ preventScroll: true });
      }
    };

    const plainButton = (label: string, click: () => void, ariaLabel?: string) => {
      const btn = doc.createElement("button");
      btn.type = "button";
      btn.className = "hilo-general-trigger is-plain";
      btn.textContent = label;
      if (ariaLabel) btn.setAttribute("aria-label", ariaLabel);
      btn.addEventListener("click", click);
      return btn;
    };

    const acpHeading = doc.createElement("h3");
    acpHeading.textContent = "ACP Agents & Quick Setup";
    const overviewRow = row(
      doc,
      "acp-overview",
      "Connection & Registry Overview",
      options?.registryHost
        ? "Checking installed ACP agents…"
        : "Install, configure provider credentials, and launch ACP agents from External Agents.",
      plainButton("Browse ACP Registry", () => openExternalAgents("")),
    );
    overviewRow.dataset.acpOverview = options?.registryHost ? "loading" : "ready";
    const overviewDescription = overviewRow.querySelector("p");
    if (overviewDescription) overviewDescription.setAttribute("aria-live", "polite");

    const presetButtons = doc.createElement("div");
    presetButtons.className = "hilo-acp-preset-actions";
    for (const preset of SUPPORTED_ACP_PRESETS) {
      const btn = plainButton(
        preset.label,
        () => openExternalAgents(preset.query),
        `Set up ${preset.label} in External Agents`,
      );
      btn.dataset.preset = preset.id;
      presetButtons.append(btn);
    }
    const presetsRow = row(
      doc,
      "acp-presets",
      "Quick Setup Presets",
      "Jump straight to a supported ACP agent to install, sign in, or save an API key",
      presetButtons,
    );
    const acpCard = card(doc, overviewRow, presetsRow);

    if (options?.registryHost) {
      const registryHost = options.registryHost;
      const renderInstalled = (installed: readonly InstalledAgent[]) => {
        if (this.disposed) return;
        overviewRow.dataset.acpOverview = installed.length > 0 ? "installed" : "empty";
        if (overviewDescription) {
          overviewDescription.textContent =
            installed.length > 0
              ? `${installed.length} ACP ${installed.length === 1 ? "agent" : "agents"} installed (${installed.map((item) => item.name).join(", ")}).`
              : "No external ACP agents installed yet. Pick a preset below to install and connect.";
        }
        for (const existing of acpCard.querySelectorAll("[data-installed-agent]")) {
          existing.remove();
        }
        for (const agent of installed) {
          const actions = doc.createElement("div");
          actions.className = "hilo-acp-preset-actions";
          if (registryHost.open) {
            const openFn = registryHost.open;
            actions.append(
              plainButton(
                "Open",
                () => void openFn.call(registryHost, agent.agentId),
                `Open ${agent.name}`,
              ),
            );
          }
          actions.append(
            plainButton(
              "Configure",
              () => openExternalAgents(agent.name),
              `Configure ${agent.name}`,
            ),
          );
          const agentRow = row(
            doc,
            `installed-${agent.agentId}`,
            agent.name,
            `Installed v${agent.version}`,
            actions,
          );
          agentRow.dataset.installedAgent = agent.agentId;
          acpCard.append(agentRow);
        }
      };

      const refreshOverview = () => {
        void registryHost
          .list(false)
          .then((listing) => renderInstalled(listing.installed))
          .catch((error: unknown) => {
            if (this.disposed) return;
            overviewRow.dataset.acpOverview = "error";
            if (overviewDescription) {
              const detail = redactDiagnosticText(
                error instanceof Error ? error.message : String(error),
              );
              overviewDescription.textContent = detail
                ? `Could not read installed ACP agents: ${detail}`
                : "Could not read installed ACP agents.";
            }
          });
      };
      refreshOverview();
      this.stopRegistryWatch = registryHost.onChanged?.(() => refreshOverview());
    }

    this.element.append(
      title,
      acpHeading,
      acpCard,
      heading,
      card(
        doc,
        row(
          doc,
          "mod-enter",
          "Submit with ⌘ + Enter",
          "⌘Enter submits chat and Enter inserts a newline",
          toggle(
            doc,
            state.submitWithModEnter,
            "hilo-general-mod-enter-label",
            (submitWithModEnter) => save({ submitWithModEnter }),
          ),
        ),
        row(
          doc,
          "new-messages",
          "New Messages",
          "What a message sent while the agent is working does",
          this.picker.element,
        ),
        row(
          doc,
          "queued-send",
          "Manually Sent Messages from Queue",
          "What Send now does with a queued message",
          this.queuePicker.element,
        ),
      ),
      executionHeading,
      execution,
    );
  }

  destroy(): void {
    this.disposed = true;
    this.stopRegistryWatch?.();
    this.picker.close();
    this.queuePicker.close();
    this.element.remove();
  }
}
