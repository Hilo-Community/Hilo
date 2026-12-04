// @vitest-environment happy-dom
import { describe, expect, it, vi } from "vitest";
import {
  type AccountPreferences,
  type AgentAccountHost,
  AgentAccountPanel,
  type AgentAccountStatus,
  AgentUnlinkPanel,
} from "./agent-account-panel.js";

const settle = async () => {
  for (let i = 0; i < 20; i++) await Promise.resolve();
};
const status = (keySaved: boolean): AgentAccountStatus => ({
  preferences: { mode: "auto", provider: null, methodId: null, extraAllowedHosts: [] },
  providers: [{ id: "openai", name: "OpenAI", keySaved }],
  authMethods: [],
  knownProfile: true,
});
const installed = {
  id: "codex-acp@1",
  agentId: "codex-acp",
  name: "Codex",
  version: "1",
  distribution: "npm",
};
function button(root: HTMLElement, label: string): HTMLButtonElement {
  const found = [...root.querySelectorAll("button")].find((item) => item.textContent === label);
  if (!found) throw new Error(`Missing ${label}`);
  return found;
}
function fake(keySaved: boolean, overrides: Partial<AgentAccountHost> = {}) {
  const order: string[] = [];
  const host: AgentAccountHost = {
    status: vi.fn(async () => status(keySaved)),
    setKey: vi.fn(async (provider: string) => {
      order.push(`key:${provider}`);
    }),
    save: vi.fn(async () => {}),
    signOut: vi.fn(async () => {
      order.push("signOut");
    }),
    ...overrides,
  };
  return { host, order };
}

describe("unlinking an agent", () => {
  it("asks first and changes nothing until it is confirmed", async () => {
    const { host } = fake(false);
    const close = vi.fn();
    const panel = new AgentUnlinkPanel(document, host, installed, close);
    await settle();
    expect(panel.element.textContent).toContain("Signs Codex out");
    expect(panel.element.textContent).not.toContain("API key");
    expect(host.signOut).not.toHaveBeenCalled();
    button(panel.element, "Cancel").click();
    expect(close).toHaveBeenCalledOnce();
    expect(host.signOut).not.toHaveBeenCalled();
    expect(host.setKey).not.toHaveBeenCalled();
    panel.dispose();
  });

  it("signs the agent out and removes the saved key, naming the sharing", async () => {
    const { host, order } = fake(true);
    const panel = new AgentUnlinkPanel(document, host, installed, () => {});
    await settle();
    expect(panel.element.textContent).toContain("saved OpenAI API key");
    expect(panel.element.textContent).toContain("every agent that uses OpenAI");
    button(panel.element, "Unlink").click();
    await settle();
    expect(host.signOut).toHaveBeenCalledWith("codex-acp");
    expect(host.setKey).toHaveBeenCalledWith("openai", null);
    // The agent's sessions stop before the key goes.
    expect(order).toEqual(["signOut", "key:openai"]);
    expect(panel.element.textContent).toContain("Unlinked. Connect Codex again");
    expect(panel.element.querySelector("button")).toBeNull();
    panel.dispose();
  });

  it("leaves a key that was never saved alone", async () => {
    const { host } = fake(false);
    const panel = new AgentUnlinkPanel(document, host, installed, () => {});
    await settle();
    button(panel.element, "Unlink").click();
    await settle();
    expect(host.signOut).toHaveBeenCalledWith("codex-acp");
    expect(host.setKey).not.toHaveBeenCalled();
    panel.dispose();
  });

  it("reports a failure instead of claiming success, and lets the user try again", async () => {
    const signOut = vi.fn().mockRejectedValueOnce(new Error("Could not stop the agent"));
    const { host } = fake(true, { signOut });
    const panel = new AgentUnlinkPanel(document, host, installed, () => {});
    await settle();
    button(panel.element, "Unlink").click();
    await settle();
    expect(panel.element.textContent).toContain("Could not stop the agent");
    expect(panel.element.textContent).not.toContain("Unlinked.");
    // The key stays when the sign-out did not happen.
    expect(host.setKey).not.toHaveBeenCalled();
    expect(button(panel.element, "Unlink").disabled).toBe(false);
    button(panel.element, "Unlink").click();
    await settle();
    expect(panel.element.textContent).toContain("Unlinked.");
    expect(host.setKey).toHaveBeenCalledWith("openai", null);
    panel.dispose();
  });
});

describe("configuring an agent account and Host-mediated keys", () => {
  const copilot = {
    id: "github-copilot-cli@1",
    agentId: "github-copilot-cli",
    name: "GitHub Copilot",
    version: "1",
    distribution: "npm",
  };

  function statefulHost() {
    let preferences: AccountPreferences = {
      mode: "auto",
      provider: null,
      methodId: null,
      extraAllowedHosts: [],
    };
    const savedKeys = new Set<string>();
    const testKey = vi.fn(async (_provider: string) => {});
    const host: AgentAccountHost = {
      status: vi.fn(async () => ({
        preferences: { ...preferences },
        providers: [
          { id: "github", name: "GitHub", keySaved: savedKeys.has("github") },
          { id: "openai", name: "OpenAI", keySaved: savedKeys.has("openai") },
          { id: "google", name: "Google", keySaved: savedKeys.has("google") },
        ],
        authMethods: [],
        knownProfile: true,
      })),
      setKey: vi.fn(async (provider: string, key: string | null) => {
        if (key === null) savedKeys.delete(provider);
        else savedKeys.add(provider);
      }),
      testKey,
      save: vi.fn(async (_agentId: string, next: AccountPreferences) => {
        preferences = { ...next };
      }),
      signOut: vi.fn(async () => {}),
    };
    return { host, testKey, getPreferences: () => preferences, savedKeys };
  }

  it("saves a provider API key, wipes the password input immediately, and enables Host-mediated mode", async () => {
    const { host, getPreferences } = statefulHost();
    const mutated = vi.fn();
    const panel = new AgentAccountPanel(document, host, copilot, () => {}, mutated);
    await settle();

    const githubInput = panel.element.querySelector<HTMLInputElement>(
      'input[aria-label="GitHub API key"]',
    );
    expect(githubInput?.type).toBe("password");
    if (!githubInput) throw new Error("Missing GitHub API key input");
    githubInput.value = "  ghu_test_secret_token  ";

    const saveButton = panel.element.querySelector<HTMLButtonElement>(
      'button[aria-label="Save GitHub API key"]',
    );
    saveButton?.click();
    // Transient secret is wiped synchronously before async Host persistence resolves.
    expect(githubInput.value).toBe("");
    await settle();

    expect(host.setKey).toHaveBeenCalledWith("github", "ghu_test_secret_token");
    expect(getPreferences()).toEqual({
      mode: "apiKey",
      provider: "github",
      methodId: null,
      extraAllowedHosts: [],
    });
    expect(panel.element.textContent).toContain("Selected mode: Host-mediated API key (GitHub).");
    expect(panel.element.textContent).toContain("Saved in OS credential store (active)");
    expect(panel.element.textContent).not.toContain("ghu_test_secret_token");
    expect(mutated).toHaveBeenCalledOnce();
    panel.dispose();
  });

  it("switches between Offline mode, saved providers, and resets mode when the active key is removed", async () => {
    const { host, getPreferences, savedKeys } = statefulHost();
    savedKeys.add("github");
    savedKeys.add("openai");
    const close = vi.fn();
    const panel = new AgentAccountPanel(document, host, copilot, close);
    await settle();

    button(panel.element, "Use offline mode").click();
    await settle();
    expect(getPreferences().mode).toBe("offline");
    expect(panel.element.textContent).toContain("Selected mode: Offline");

    button(panel.element, "Use OpenAI key").click();
    await settle();
    expect(getPreferences()).toMatchObject({ mode: "apiKey", provider: "openai" });
    expect(panel.element.textContent).toContain("Selected mode: Host-mediated API key (OpenAI).");

    button(panel.element, "Remove OpenAI key").click();
    await settle();
    expect(host.setKey).toHaveBeenCalledWith("openai", null);
    expect(getPreferences()).toMatchObject({ mode: "auto", provider: null });

    button(panel.element, "Close").click();
    expect(close).toHaveBeenCalledOnce();
    panel.dispose();
  });

  it("rejects empty or invalid secrets and clears typed input on dispose", async () => {
    const { host } = statefulHost();
    const panel = new AgentAccountPanel(document, host, copilot, () => {});
    await settle();

    const saveButton = () =>
      panel.element.querySelector<HTMLButtonElement>('button[aria-label="Save GitHub API key"]');
    saveButton()?.click();
    await settle();
    expect(host.setKey).not.toHaveBeenCalled();
    expect(panel.element.textContent).toContain("Enter an API key.");

    const input = panel.element.querySelector<HTMLInputElement>(
      'input[aria-label="GitHub API key"]',
    );
    if (!input) throw new Error("Missing GitHub input");
    input.value = "bad\0key";
    saveButton()?.click();
    expect(input.value).toBe("");
    await settle();
    expect(host.setKey).not.toHaveBeenCalled();
    expect(panel.element.textContent).toContain("API key contains invalid characters.");

    input.value = "unsubmitted-secret";
    panel.dispose();
    expect(input.value).toBe("");
  });

  it("displays an error alert and keeps preferences unchanged when connection or key verification fails", async () => {
    const { host, testKey, getPreferences, savedKeys } = statefulHost();
    vi.mocked(host.setKey).mockRejectedValueOnce(
      new Error(
        "Invalid Google API key for Google AI Studio (HTTP 400): keys starting with 'AQ.' are Google Cloud Vertex AI Express keys",
      ),
    );
    const panel = new AgentAccountPanel(document, host, copilot, () => {});
    await settle();

    const googleInput = panel.element.querySelector<HTMLInputElement>(
      'input[aria-label="Google API key"]',
    );
    if (!googleInput) throw new Error("Missing Google input");
    googleInput.value = "AQ.fake_test_vertex_key";
    panel.element
      .querySelector<HTMLButtonElement>('button[aria-label="Save Google API key"]')
      ?.click();
    expect(googleInput.value).toBe("");
    await settle();

    expect(savedKeys.has("google")).toBe(false);
    expect(getPreferences().mode).toBe("auto");
    const alert = panel.element.querySelector('[role="alert"]');
    expect(alert?.textContent).toContain("Vertex AI Express");
    expect(alert?.getAttribute("data-tone")).toBe("error");

    // Testing an already-saved key also surfaces verification failures as an alert.
    savedKeys.add("google");
    panel.reload();
    await settle();
    testKey.mockRejectedValueOnce(new Error("Connection test failed: could not reach Google"));
    panel.element
      .querySelector<HTMLButtonElement>('button[aria-label="Test Google API key"]')
      ?.click();
    await settle();
    expect(testKey).toHaveBeenCalledWith("google");
    expect(panel.element.querySelector('[role="alert"]')?.textContent).toContain(
      "Connection test failed: could not reach Google",
    );
    panel.dispose();
  });

  it("offers to start hilo-netguard when stopped, surfaces UAC refusal, and clears the warning once started", async () => {
    let netguardRunning = false;
    const startNetguard = vi.fn(async () => {
      netguardRunning = true;
    });
    const { host } = statefulHost();
    host.startNetguard = startNetguard;
    vi.mocked(host.status).mockImplementation(async () => ({
      preferences: { mode: "auto", provider: null, methodId: null, extraAllowedHosts: [] },
      providers: [{ id: "google", name: "Google", keySaved: true }],
      authMethods: [],
      knownProfile: true,
      runtimeNotes: netguardRunning
        ? []
        : ["Windows sandbox network service (hilo-netguard) is not running."],
      netguardCanStart: !netguardRunning,
    }));

    const mutated = vi.fn();
    const panel = new AgentAccountPanel(document, host, copilot, () => {}, mutated);
    await settle();

    expect(panel.element.textContent).toContain("hilo-netguard");
    const startButton = () =>
      panel.element.querySelector<HTMLButtonElement>(
        '.hilo-agent-account-warning button[aria-label="Start hilo-netguard service"]',
      );
    expect(startButton()).not.toBeNull();

    // First attempt: user cancels UAC prompt -> error alert, button remains enabled to retry.
    startNetguard.mockRejectedValueOnce(
      new Error("Administrator authorization (UAC) was cancelled; hilo-netguard was not started."),
    );
    startButton()?.click();
    await settle();
    expect(panel.element.querySelector('[role="alert"]')?.textContent).toContain("UAC");
    expect(startButton()?.disabled).toBe(false);
    expect(mutated).not.toHaveBeenCalled();

    // Second attempt: UAC accepted -> service starts, warning & button disappear, sibling panels notified.
    startButton()?.click();
    await settle();
    expect(startNetguard).toHaveBeenCalledTimes(2);
    expect(startButton()).toBeNull();
    expect(panel.element.textContent).not.toContain("is not running");
    expect(panel.element.textContent).toContain(
      "Windows sandbox network service (hilo-netguard) is running.",
    );
    expect(mutated).toHaveBeenCalledOnce();
    panel.dispose();
  });
});
