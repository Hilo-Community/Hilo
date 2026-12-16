import { browserStorage } from "./ui-preferences.js";

export const NEW_MESSAGE_MODES = ["Queue", "Interrupt"] as const;
export type NewMessageMode = (typeof NEW_MESSAGE_MODES)[number];

export interface AgentPreferences {
  readonly submitWithModEnter: boolean;
  /** What a message sent while the agent is working does. */
  readonly newMessages: NewMessageMode;
}

export const AGENT_PREFERENCES_KEY = "hilo.settings.agents.v1";
const DEFAULTS: AgentPreferences = { submitWithModEnter: false, newMessages: "Queue" };

/** Read fresh each time: the Settings window writes it from another document. */
export function readAgentPreferences(doc: Document): AgentPreferences {
  try {
    const data = JSON.parse(browserStorage(doc)?.getItem(AGENT_PREFERENCES_KEY) ?? "null");
    return {
      submitWithModEnter: data?.submitWithModEnter === true,
      newMessages: NEW_MESSAGE_MODES.find((m) => m === data?.newMessages) ?? DEFAULTS.newMessages,
    };
  } catch {
    return DEFAULTS;
  }
}

export function saveAgentPreferences(doc: Document, next: AgentPreferences): void {
  try {
    browserStorage(doc)?.setItem(AGENT_PREFERENCES_KEY, JSON.stringify(next));
  } catch {
    /* The choice still applies while Settings stays open. */
  }
}
