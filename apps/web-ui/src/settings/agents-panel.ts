import {
  type AgentPreferences,
  NEW_MESSAGE_MODES,
  type NewMessageMode,
  readAgentPreferences,
  saveAgentPreferences,
} from "../state/agent-preferences.js";
import { Picker, card, row, toggle } from "./controls.js";

type MenuChoice = NewMessageMode | "Steer";

/** How the agent conversation takes what is typed into it. */
export class AgentsPanel {
  readonly element: HTMLElement;
  private readonly picker: Picker<MenuChoice>;
  private readonly queuePicker: Picker<"Steer" | "Interrupt">;

  constructor(doc: Document) {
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
    this.element.append(
      title,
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
    this.picker.close();
    this.queuePicker.close();
    this.element.remove();
  }
}
