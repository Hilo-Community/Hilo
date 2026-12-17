import { SPINNER_ICON } from "../../settings/agents/agent-marks.js";
import { UI_STRINGS, uiText } from "../../ui/ui-strings.js";
import type { AgentHandle, AgentStore } from "../store.js";

/**
 * The one-time code in an agent's sign-in message ("Sign in to ChatGPT and enter this code:
 * ABCD-1234"), or null when the message has none. Letters, digits and dashes only: anything else
 * is never shown as a code.
 */
export function signInCode(message: string): string | null {
  const found = /code:\s*(\S+)/i.exec(message);
  const code = found?.[1]?.replace(/[.,;:!]+$/, "");
  return code && /^[A-Za-z0-9-]{4,32}$/.test(code) ? code : null;
}

function hostOf(url: string): string {
  try {
    return new URL(url).hostname;
  } catch {
    return "";
  }
}

async function copy(doc: Document, text: string): Promise<boolean> {
  try {
    await doc.defaultView?.navigator.clipboard.writeText(text);
    return true;
  } catch {
    return false;
  }
}

/**
 * Sign-in requests from the agent. The page is opened by the Host (only the allowlisted address
 * the Host kept, never one the page supplies) as soon as the request arrives; this card shows
 * the code to type there and waits for the agent to report that the sign-in is complete.
 */
export function authenticationCards(
  doc: Document,
  store: AgentStore,
  handle: AgentHandle | null,
  run: (action: () => Promise<void>) => void,
): HTMLElement[] {
  return store.getState().elicitations.map((request) => {
    const card = doc.createElement("section");
    card.className = "hilo-agent-authentication";
    card.setAttribute("aria-label", "Agent account sign-in");

    const head = doc.createElement("div");
    head.className = "hilo-agent-authentication-head";
    const title = doc.createElement("strong");
    title.textContent = UI_STRINGS.agent.signInTitle;
    const host = doc.createElement("span");
    host.className = "hilo-agent-authentication-host";
    host.textContent = hostOf(request.url) || "Invalid authentication URL";
    head.append(title, host);
    card.append(head);

    const code = signInCode(request.message);
    const intro = doc.createElement("p");
    // Agent text is only ever shown as text, never as HTML.
    intro.textContent = code ? UI_STRINGS.agent.signInCode : UI_STRINGS.agent.signInNoCode;
    card.append(intro);

    if (code) {
      // Only the code is shown; clicking it (or Enter / Space on it) copies it. Not a <button>, so
      // the panel's small button style does not apply to it.
      const value = doc.createElement("div");
      value.className = "hilo-agent-authentication-code";
      value.textContent = code;
      value.tabIndex = 0;
      value.setAttribute("role", "button");
      value.title = UI_STRINGS.agent.signInCopyHint;
      value.setAttribute("aria-label", `${UI_STRINGS.agent.signInCopyHint}: ${code}`);
      const copyCode = () =>
        run(async () => {
          if (!(await copy(doc, code))) return;
          value.dataset.copied = "true";
          value.setAttribute("aria-label", UI_STRINGS.agent.signInCopied);
          doc.defaultView?.setTimeout(() => {
            delete value.dataset.copied;
            value.setAttribute("aria-label", `${UI_STRINGS.agent.signInCopyHint}: ${code}`);
          }, 1500);
        });
      value.addEventListener("click", copyCode);
      value.addEventListener("keydown", (event) => {
        if (event.key !== "Enter" && event.key !== " ") return;
        event.preventDefault();
        copyCode();
      });
      card.append(value);
    }

    const status = doc.createElement("p");
    status.className = "hilo-agent-authentication-status";
    status.setAttribute("role", "status");
    status.setAttribute("aria-live", "polite");
    if (request.accepted) {
      // The spinner is a constant of this app (agent-marks.ts), never agent-supplied markup.
      const spinner = doc.createElement("span");
      spinner.className = "hilo-agent-busy";
      spinner.setAttribute("aria-hidden", "true");
      spinner.innerHTML = SPINNER_ICON;
      status.append(spinner, UI_STRINGS.agent.signInWaiting);
    }
    card.append(status);

    const actions = doc.createElement("div");
    actions.className = "hilo-agent-authentication-actions";
    const act = (label: string, action: "accept" | "cancel" | "open", answers: boolean) => {
      const button = doc.createElement("button");
      button.type = "button";
      button.textContent = label;
      button.addEventListener("click", () =>
        run(async () => {
          if (!handle?.elicit) throw new Error("Account sign-in controls are unavailable.");
          await handle.elicit(request.id, action);
          if (answers)
            store.answeredElicitation(request.id, action === "accept" ? "accept" : "cancel");
        }),
      );
      actions.append(button);
    };
    // Normally already open: this is the way back when the browser did not open or was closed.
    if (request.accepted) act(UI_STRINGS.agent.signInOpenAgain, "open", false);
    else act(UI_STRINGS.agent.signInOpen, "accept", true);
    act(UI_STRINGS.agent.cancel, "cancel", true);
    card.append(actions);
    return card;
  });
}

/** A method that wants an API key: the key lives in Settings, never in an agent's sign-in. */
const API_KEY_METHOD = /api[\s_-]?key/i;

export interface AuthChoiceCardOptions {
  readonly openSettings?: () => void;
  readonly settingsLabel?: string;
}

/**
 * The agent needs the user to sign in and offers several ways. Each is a button; nothing starts
 * until one is pressed. The agent's own text is only ever shown as text.
 */
export function authChoiceCard(
  doc: Document,
  agentName: string,
  methods: readonly { id: string; name: string; type?: string }[],
  choose: (methodId: string) => void,
  options?: AuthChoiceCardOptions,
): HTMLElement | null {
  const offered = methods.filter(
    (m) => m.type === "terminal" || (!API_KEY_METHOD.test(m.id) && !API_KEY_METHOD.test(m.name)),
  );
  const hasApiKeyMethod = methods.some(
    (m) => m.type !== "terminal" && (API_KEY_METHOD.test(m.id) || API_KEY_METHOD.test(m.name)),
  );
  const canConfigureKeyInSettings = Boolean(hasApiKeyMethod && options?.openSettings);
  if (offered.length === 0 && !canConfigureKeyInSettings) return null;
  const card = doc.createElement("section");
  card.className = "hilo-agent-auth-choice";
  card.setAttribute("aria-label", "Agent account sign-in");
  const title = doc.createElement("strong");
  title.textContent = uiText.authenticateTo(agentName);
  const intro = doc.createElement("p");
  intro.textContent =
    offered.length > 0
      ? UI_STRINGS.agent.chooseAuth
      : "Provider API keys are managed securely in Settings and are never entered into chat.";
  const actions = doc.createElement("div");
  actions.className = "hilo-agent-auth-choice-actions";
  for (const method of offered) {
    const button = doc.createElement("button");
    button.type = "button";
    button.textContent = method.name;
    button.addEventListener("click", () => choose(method.id));
    actions.append(button);
  }
  if (canConfigureKeyInSettings && options?.openSettings) {
    const openSettings = options.openSettings;
    const settingsButton = doc.createElement("button");
    settingsButton.type = "button";
    settingsButton.dataset.action = "open-settings";
    settingsButton.textContent = options.settingsLabel ?? "Configure API key in Settings";
    settingsButton.addEventListener("click", () => openSettings());
    actions.append(settingsButton);
  }
  card.append(title, intro, actions);
  return card;
}
