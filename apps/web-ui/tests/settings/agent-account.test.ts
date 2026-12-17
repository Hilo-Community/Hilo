// @vitest-environment happy-dom
import { describe, expect, it, vi } from "vitest";
import {
  type AccountPreferences,
  type AgentAccountHost,
  AgentAccountPanel,
  type AgentAccountStatus,
  AgentUnlinkPanel,
} from "../../src/settings/agents/agent-account-panel.js";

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
    button(panel.element, "Disconnect").click();
    await settle();
    expect(host.signOut).toHaveBeenCalledWith("codex-acp");
    expect(host.setKey).toHaveBeenCalledWith("openai", null);
    // The agent's sessions stop before the key goes.
    expect(order).toEqual(["signOut", "key:openai"]);
    expect(panel.element.textContent).toContain("Disconnected. Connect Codex again");
    expect(panel.element.querySelector("button")).toBeNull();
    panel.dispose();
  });

  it("leaves a key that was never saved alone", async () => {
    const { host } = fake(false);
    const panel = new AgentUnlinkPanel(document, host, installed, () => {});
    await settle();
    button(panel.element, "Disconnect").click();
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
    button(panel.element, "Disconnect").click();
    await settle();
    expect(panel.element.textContent).toContain("Could not stop the agent");
    expect(panel.element.textContent).not.toContain("Disconnected.");
    // The key stays when the sign-out did not happen.
    expect(host.setKey).not.toHaveBeenCalled();
    expect(button(panel.element, "Disconnect").disabled).toBe(false);
    button(panel.element, "Disconnect").click();
    await settle();
    expect(panel.element.textContent).toContain("Disconnected.");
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

  function statefulHost(codexAccountAvailable = false) {
    let preferences: AccountPreferences = {
      mode: "auto",
      provider: null,
      methodId: null,
      extraAllowedHosts: [],
    };
    const savedKeys = new Set<string>();
    const openLink = vi.fn(async (_url: string) => {});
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
        codexAccountAvailable,
      })),
      setKey: vi.fn(async (provider: string, key: string | null) => {
        if (key === null) savedKeys.delete(provider);
        else savedKeys.add(provider);
      }),
      openLink,
      save: vi.fn(async (_agentId: string, next: AccountPreferences) => {
        preferences = { ...next };
      }),
      signOut: vi.fn(async () => {}),
    };
    return { host, openLink, getPreferences: () => preferences, savedKeys };
  }

  it("selects ChatGPT account mode without changing a saved OpenAI key", async () => {
    const { host, getPreferences, savedKeys } = statefulHost(true);
    savedKeys.add("openai");
    const panel = new AgentAccountPanel(document, host, installed);
    await settle();
    button(panel.element, "ChatGPT account").click();
    await settle();
    expect(getPreferences().mode).toBe("account");
    expect(host.setKey).not.toHaveBeenCalled();
    expect(panel.element.textContent).toContain("Open Codex to sign in with a device code.");
    panel.dispose();
  });

  it("saves a provider API key, wipes the password input immediately, and enables Host-mediated mode", async () => {
    const { host, getPreferences } = statefulHost();
    const mutated = vi.fn();
    const panel = new AgentAccountPanel(document, host, copilot, mutated);
    await settle();

    const githubInput = panel.element.querySelector<HTMLInputElement>(
      'input[aria-label="GitHub API key"]',
    );
    const section = githubInput?.closest("section");
    expect(section?.querySelector("h4")?.textContent).toBe("GitHub API Key");
    expect(section?.querySelector("p")?.textContent).toContain("GitHub token");
    expect(section?.querySelector("label")?.textContent).toBe("API Key");
    expect(githubInput?.type).toBe("password");
    expect(githubInput?.matches(".hilo-field.hilo-field--inline")).toBe(true);
    if (!githubInput) throw new Error("Missing GitHub API key input");
    githubInput.value = "  ghu_test_secret_token  ";

    expect(panel.element.querySelector('[aria-label="Save GitHub API key"]')).toBeNull();
    vi.useFakeTimers();
    try {
      githubInput.dispatchEvent(new Event("input"));
      vi.advanceTimersByTime(600);
      githubInput.dispatchEvent(new Event("input"));
      vi.advanceTimersByTime(600);
      expect(host.setKey).not.toHaveBeenCalled();
      vi.advanceTimersByTime(300);
    } finally {
      vi.useRealTimers();
    }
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
    expect(
      panel.element.querySelector('[data-provider="github"] .hilo-agent-account-badge')
        ?.textContent,
    ).toBe("Active");
    expect(panel.element.textContent).not.toContain("ghu_test_secret_token");
    expect(
      panel.element.querySelector('[data-provider="github"] [role="status"]')?.textContent,
    ).toBe("");
    expect(mutated).toHaveBeenCalledOnce();
    panel.dispose();
  });

  it("queues edits during verification and cancels empty or disposed fields", async () => {
    const { host } = statefulHost();
    const panel = new AgentAccountPanel(document, host, copilot);
    await settle();
    const [first, second, third] = panel.element.querySelectorAll("input");
    if (!first || !second || !third) throw new Error("Missing provider inputs");
    vi.useFakeTimers();
    try {
      for (const input of [first, second, third]) {
        input.value = "fake";
        input.dispatchEvent(new Event("input"));
      }
      third.value = "";
      third.dispatchEvent(new Event("input"));
      vi.advanceTimersByTime(900);
      await settle();
      expect(host.setKey).toHaveBeenCalledTimes(2);
      expect(host.setKey).toHaveBeenNthCalledWith(2, "openai", "fake");
      const next = panel.element.querySelector("input");
      if (!next) throw new Error("Missing refreshed input");
      next.value = "pending";
      next.dispatchEvent(new Event("input"));
      panel.dispose();
      vi.advanceTimersByTime(1000);
      expect(host.setKey).toHaveBeenCalledTimes(2);
      expect(next.value).toBe("");
    } finally {
      vi.useRealTimers();
    }
  });

  it("opens provider help without exposing credentials and applies a pasted key immediately", async () => {
    const { host, getPreferences, savedKeys, openLink } = statefulHost();
    savedKeys.add("github");
    const panel = new AgentAccountPanel(document, host, copilot);
    await settle();
    expect(
      panel.element.querySelector('[aria-label="Close"], .hilo-registry-menu-trigger'),
    ).toBeNull();
    const links = [...panel.element.querySelectorAll("a")];
    expect(links.map((link) => link.hostname)).toEqual([
      "docs.github.com",
      "help.openai.com",
      "ai.google.dev",
    ]);
    links[1]?.click();
    expect(openLink).toHaveBeenCalledWith(links[1]?.href);
    expect(host.setKey).not.toHaveBeenCalled();

    panel.element.querySelector<HTMLButtonElement>(".hilo-general-trigger")?.click();
    button(panel.element, "Offline").click();
    await settle();
    expect(getPreferences().mode).toBe("offline");
    expect(panel.element.querySelector(".hilo-agent-account-notice")?.textContent).toBe("");
    expect(panel.element.textContent).toContain("Selected mode: Offline");
    const input = panel.element.querySelector<HTMLInputElement>('[aria-label="OpenAI API key"]');
    if (!input) throw new Error("Missing OpenAI field");
    input.value = "fake-pasted-key";
    input.dispatchEvent(new InputEvent("input", { inputType: "insertFromPaste" }));
    expect(host.setKey).toHaveBeenCalledWith("openai", "fake-pasted-key");
    expect(input.value).toBe("");
    await settle();
    expect(getPreferences()).toMatchObject({ mode: "apiKey", provider: "openai" });
    expect(panel.element.textContent).toContain("Selected mode: Host-mediated API key (OpenAI).");
    expect(panel.element.querySelector(".hilo-agent-account-provider button")).toBeNull();
    panel.dispose();
  });

  it("rejects empty or invalid secrets and clears typed input on dispose", async () => {
    const { host } = statefulHost();
    const panel = new AgentAccountPanel(document, host, copilot);
    await settle();

    const input = panel.element.querySelector<HTMLInputElement>(
      'input[aria-label="GitHub API key"]',
    );
    if (!input) throw new Error("Missing GitHub input");
    input.dispatchEvent(new Event("input"));
    expect(host.setKey).not.toHaveBeenCalled();
    input.value = "bad\0key";
    input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter" }));
    expect(input.value).toBe("");
    await settle();
    expect(host.setKey).not.toHaveBeenCalled();
    expect(panel.element.textContent).toContain("API key contains invalid characters.");

    input.value = "unsubmitted-secret";
    input.dispatchEvent(new Event("input"));
    expect(panel.element.querySelector('[role="alert"]')).toBeNull();
    panel.dispose();
    expect(input.value).toBe("");
  });

  it("gives each rejected key five seconds before dismissing its alert", async () => {
    vi.useFakeTimers();
    try {
      const { host } = statefulHost();
      vi.mocked(host.setKey).mockRejectedValue(new Error("Invalid key"));
      const panel = new AgentAccountPanel(document, host, copilot);
      await settle();
      const input = panel.element.querySelector<HTMLInputElement>('input[type="password"]');
      if (!input) throw new Error("Missing key input");
      const paste = async () => {
        input.value = "fake-key";
        input.dispatchEvent(new InputEvent("input", { inputType: "insertFromPaste" }));
        await settle();
      };
      await paste();
      expect(panel.element.textContent).toContain("Invalid key");
      vi.advanceTimersByTime(3000);
      await paste();
      vi.advanceTimersByTime(4999);
      expect(panel.element.textContent).toContain("Invalid key");
      vi.advanceTimersByTime(1);
      expect(panel.element.querySelector('[role="alert"]')).toBeNull();
      expect(panel.element.textContent).not.toContain("Invalid key");
      panel.dispose();
    } finally {
      vi.useRealTimers();
    }
  });

  it("displays an error alert and keeps preferences unchanged when connection or key verification fails", async () => {
    const { host, getPreferences, savedKeys } = statefulHost();
    vi.mocked(host.setKey).mockRejectedValueOnce(
      new Error(
        "Invalid Google API key for Google AI Studio (HTTP 400): keys starting with 'AQ.' are Google Cloud Vertex AI Express keys",
      ),
    );
    const panel = new AgentAccountPanel(document, host, copilot);
    await settle();

    const googleInput = panel.element.querySelector<HTMLInputElement>(
      'input[aria-label="Google API key"]',
    );
    if (!googleInput) throw new Error("Missing Google input");
    googleInput.value = "AQ.fake_test_vertex_key";
    googleInput.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter" }));
    expect(googleInput.value).toBe("");
    await settle();

    expect(savedKeys.has("google")).toBe(false);
    expect(getPreferences().mode).toBe("auto");
    const alert = panel.element.querySelector('[role="alert"]');
    expect(alert?.parentElement?.dataset.provider).toBe("google");
    expect(alert?.textContent).toContain("Vertex AI Express");
    expect(alert?.getAttribute("data-tone")).toBe("error");

    // A replacement is verified automatically too. A rejected one keeps the saved key.
    savedKeys.add("google");
    panel.reload();
    await settle();
    vi.mocked(host.setKey).mockRejectedValueOnce(new Error("Connection test failed"));
    const replacement = panel.element.querySelector<HTMLInputElement>(
      '[aria-label="Google API key"]',
    );
    if (!replacement) throw new Error("Missing replacement field");
    replacement.value = "fake-replacement";
    replacement.dispatchEvent(new InputEvent("input", { inputType: "insertFromPaste" }));
    await settle();
    expect(host.save).not.toHaveBeenCalled();
    expect(savedKeys.has("google")).toBe(true);
    expect(panel.element.querySelector('[role="alert"]')?.textContent).toContain(
      "Connection test failed",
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
    const panel = new AgentAccountPanel(document, host, copilot, mutated);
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
    expect(panel.element.querySelector(".hilo-agent-account-notice")?.textContent).toBe("");
    expect(mutated).toHaveBeenCalledOnce();
    panel.dispose();
  });

  it("renders accessible connection readiness badges and redacts secrets from verification errors", async () => {
    const { host, savedKeys } = statefulHost();
    const panel = new AgentAccountPanel(document, host, copilot);
    await settle();

    const readiness = () =>
      panel.element.querySelector<HTMLElement>(".hilo-agent-account-readiness");
    expect(readiness()?.getAttribute("aria-live")).toBe("polite");
    expect(readiness()?.dataset.status).toBe("key-required");
    expect(readiness()?.textContent).toContain("API key required");

    // Rejected key verification error echoing a raw secret is scrubbed before entering the DOM.
    vi.mocked(host.setKey).mockRejectedValueOnce(
      new Error("Provider rejected Bearer sk-proj-leakedsecret1234567890"),
    );
    const input = panel.element.querySelector<HTMLInputElement>(
      'input[aria-label="OpenAI API key"]',
    );
    if (!input) throw new Error("Missing OpenAI input");
    input.value = "sk-proj-leakedsecret1234567890";
    input.dispatchEvent(new InputEvent("input", { inputType: "insertFromPaste" }));
    await settle();

    const alert = panel.element.querySelector('[role="alert"]');
    expect(alert?.textContent).toContain("[REDACTED]");
    expect(panel.element.textContent).not.toContain("sk-proj-leakedsecret1234567890");

    // Once a key is saved, readiness transitions to "ready".
    savedKeys.add("openai");
    panel.reload();
    await settle();
    expect(readiness()?.dataset.status).toBe("ready");
    expect(readiness()?.textContent).toContain("Ready");

    panel.dispose();
  });
});
