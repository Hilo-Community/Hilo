// @vitest-environment happy-dom
import { HiloEditorView, InMemoryBinaryHostBridge } from "@hilo/editor-cm6";
import { describe, expect, it, vi } from "vitest";
import { CockpitDomController, createCockpitStoreBundle } from "../../src/index.js";
import { AgentRegistryPanel } from "../../src/settings/agents/agent-registry-panel.js";
import {
  type AgentRegistryHost,
  type AgentRegistryListing,
  type AgentRegistryState,
  AgentRegistryStore,
  type InstalledAgent,
  type RegistryAgent,
  visibleRows,
} from "../../src/settings/agents/agent-registry.js";
import { SettingsPage } from "../../src/settings/settings-page.js";
import { WORK_MODE_KEY, readWorkMode, saveWorkMode } from "../../src/stores/work-mode.js";

const settingsSearch = (root: ParentNode, label = "Search settings") => {
  const search = root.querySelector<HTMLInputElement>(`input[aria-label="${label}"]`);
  if (!search) throw new Error(`Missing ${label} field`);
  return search;
};
const editSearch = (search: HTMLInputElement, value: string) => {
  search.value = value;
  search.dispatchEvent(new Event("input", { bubbles: true }));
};
const settle = async () => {
  for (let i = 0; i < 20; i++) await Promise.resolve();
};

function agent(id: string, extra: Partial<RegistryAgent> = {}): RegistryAgent {
  return {
    id,
    name: id.toUpperCase(),
    version: "1.0.0",
    description: `The ${id} agent`,
    repository: null,
    website: null,
    license: "MIT",
    licenseUrl: null,
    distribution: "binary",
    blocked: null,
    ...extra,
  };
}

function installed(agentId: string, version = "1.0.0"): InstalledAgent {
  return {
    id: `${agentId}@${version}`,
    agentId,
    name: agentId.toUpperCase(),
    version,
    distribution: "binary",
  };
}

function listing(
  agents: RegistryAgent[],
  installedAgents: InstalledAgent[] = [],
  extra: Partial<AgentRegistryListing> = {},
): AgentRegistryListing {
  return {
    agents,
    installed: installedAgents,
    origin: "network",
    refreshError: null,
    ...extra,
  };
}

/** A Host whose answers the test controls. */
function fakeHost(initial: AgentRegistryListing) {
  let current = initial;
  const host: AgentRegistryHost = {
    list: vi.fn(async () => current),
    install: vi.fn(async (agentId: string, version: string) => {
      const done = installed(agentId, version);
      current = { ...current, installed: [...current.installed, done] };
      return done;
    }),
    uninstall: vi.fn(async (id: string) => {
      current = { ...current, installed: current.installed.filter((item) => item.id !== id) };
    }),
  };
  return {
    host,
    set: (next: AgentRegistryListing) => {
      current = next;
    },
  };
}

const buttons = (root: ParentNode, label: string) =>
  [...root.querySelectorAll("button")].filter((b) => b.getAttribute("aria-label") === label);
const click = (root: ParentNode, label: string) => {
  const found = buttons(root, label)[0];
  if (!found) throw new Error(`no button "${label}"`);
  found.click();
};
const cards = (root: ParentNode) => [...root.querySelectorAll<HTMLElement>(".hilo-registry-card")];

describe("agent registry state", () => {
  it("shows local rows on the opening click while the network is still pending", async () => {
    const { host } = fakeHost(listing([agent("cached")], [installed("cached")]));
    let finish!: (value: AgentRegistryListing) => void;
    const remote = new Promise<AgentRegistryListing>((resolve) => {
      finish = resolve;
    });
    const page = new SettingsPage(document, { agentRegistry: host });
    page.showGeneral();
    await settle();
    expect(vi.mocked(host.list).mock.calls).toEqual([[false]]);
    vi.mocked(host.list).mockReturnValueOnce(remote);
    page.showExternalAgents();
    expect(buttons(page.element, "CACHED settings")).toHaveLength(1);
    expect(page.element.querySelector(".hilo-registry-alert")?.hasAttribute("hidden")).toBe(true);
    finish(listing([agent("new")]));
    await settle();
    expect(cards(page.element).map((c) => c.dataset.agent)).toEqual(["new"]);
    page.showGeneral();
    page.showExternalAgents();
    expect(vi.mocked(host.list).mock.calls).toEqual([[false], [true]]);
    page.destroy();
  });

  it("ignores a local snapshot that arrives after the fresh catalog", async () => {
    const { host } = fakeHost(listing([agent("new")]));
    let finish!: (value: AgentRegistryListing) => void;
    vi.mocked(host.list).mockReturnValueOnce(
      new Promise((resolve) => {
        finish = resolve;
      }),
    );
    const page = new SettingsPage(document, { agentRegistry: host });
    page.showExternalAgents();
    await settle();
    finish(listing([agent("old")]));
    await settle();
    expect(cards(page.element).map((c) => c.dataset.agent)).toEqual(["new"]);
    page.destroy();
  });

  it("keeps the sidebar and matching sections mounted across searches", async () => {
    const { host } = fakeHost(listing([agent("codex")]));
    const page = new SettingsPage(document, { agentRegistry: host });
    document.body.append(page.element);
    page.showGeneral();
    const nav = page.element.querySelector(".hilo-settings-nav-label");
    const search = settingsSearch(page.element);
    editSearch(search, "reg");
    const result = page.element.querySelector('[data-section="external-agents"]');
    expect(result).not.toBeNull();
    editSearch(search, "registry");
    expect(page.element.querySelector('[data-section="external-agents"]')).toBe(result);
    editSearch(search, "");
    page.showExternalAgents();
    await settle();
    expect(page.element.querySelector(".hilo-settings-nav-label")).toBe(nav);
    expect(vi.mocked(host.list).mock.calls).toEqual([[false], [true]]);
    page.destroy();
  });

  it("returns an existing Settings page to External Agents after a filtered search", async () => {
    const { host } = fakeHost(listing([agent("codex")]));
    const page = new SettingsPage(document, { agentRegistry: host });
    page.show();
    const search = settingsSearch(page.element);
    editSearch(search, "no matching section");
    expect(page.element.textContent).toContain("No settings found");
    page.showExternalAgents();
    await settle();
    expect(search.value).toBe("");
    expect(page.element.querySelector(".hilo-registry")).not.toBeNull();
    page.destroy();
  });
  it("opens installed agents only when Open is clicked, alongside the current action", async () => {
    const fake = fakeHost(listing([agent("codex")], [installed("codex")]));
    const open = vi.fn(async () => {});
    const panel = new AgentRegistryPanel(document, { ...fake.host, open });
    await settle();
    expect(open).not.toHaveBeenCalled();
    expect(buttons(panel.element, "Open CODEX")).toHaveLength(0);
    click(panel.element, "CODEX settings");
    expect(open).not.toHaveBeenCalled();
    const button = buttons(panel.element, "Open CODEX")[0];
    expect(button?.textContent).toBe("Open");
    expect(button?.querySelector("svg")).toBeNull();
    expect(button?.classList.contains("hilo-registry-ghost")).toBe(false);
    expect(buttons(panel.element, "Remove CODEX")).toHaveLength(1);
    button?.click();
    await settle();
    expect(open).toHaveBeenCalledWith("codex");
    panel.destroy();
  });
  it("loads the catalog and the installed agents", async () => {
    const { host } = fakeHost(listing([agent("a")], [installed("a")]));
    const store = new AgentRegistryStore(host);
    expect(store.getState().loading).toBe(true);
    await store.load();
    const state = store.getState();
    expect(state.loading).toBe(false);
    expect(state.agents.map((a) => a.id)).toEqual(["a"]);
    expect(state.installed.map((a) => a.agentId)).toEqual(["a"]);
    expect(host.list).toHaveBeenCalledWith(true);
  });

  it("reports a listing that cannot be loaded and keeps what it had", async () => {
    const { host } = fakeHost(listing([agent("a")]));
    const store = new AgentRegistryStore(host);
    await store.load();
    vi.mocked(host.list).mockRejectedValueOnce(new Error("The registry could not be reached"));
    await store.load();
    expect(store.getState().error).toBe("The registry could not be reached");
    expect(store.getState().agents).toHaveLength(1);
    await store.load();
    expect(store.getState().error).toBe("");
  });

  it("installs the exact version it is showing, then reloads from the Host without the network", async () => {
    const { host } = fakeHost(listing([agent("a", { version: "2.0.0" })]));
    const store = new AgentRegistryStore(host);
    await store.load();
    await store.install(store.getState().agents[0] as RegistryAgent);
    expect(host.install).toHaveBeenCalledWith("a", "2.0.0");
    expect(host.list).toHaveBeenLastCalledWith(false);
    expect(store.getState().installed[0]?.version).toBe("2.0.0");
    expect(store.getState().notice).toContain("installed");
    expect(store.getState().pending).toEqual({});
  });

  it("does not report the registry as unreachable after an install that did not refresh", async () => {
    const { host } = fakeHost(listing([agent("a")]));
    // The Host answers from its saved catalog whenever the registry is not asked.
    host.list = vi.fn(async (refresh: boolean) => ({
      ...listing([agent("a")]),
      origin: refresh ? ("network" as const) : ("saved" as const),
    }));
    const store = new AgentRegistryStore(host);
    await store.load(true);
    await store.install(store.getState().agents[0] as RegistryAgent);
    expect(store.getState().origin).toBe("network");
    expect(store.getState().refreshError).toBeNull();
  });

  it("does nothing when the user declines the Host's confirmation", async () => {
    const { host } = fakeHost(listing([agent("a")]));
    vi.mocked(host.install).mockResolvedValueOnce(null);
    const store = new AgentRegistryStore(host);
    await store.load();
    await store.install(store.getState().agents[0] as RegistryAgent);
    expect(store.getState().notice).toBe("");
    expect(store.getState().failures).toEqual({});
    expect(store.getState().installed).toEqual([]);
    expect(host.list).toHaveBeenCalledTimes(1);
  });

  it("never asks the Host to install an agent that is blocked", async () => {
    const { host } = fakeHost(listing([agent("a", { blocked: "No checksum" })]));
    const store = new AgentRegistryStore(host);
    await store.load();
    await store.install(store.getState().agents[0] as RegistryAgent);
    expect(host.install).not.toHaveBeenCalled();
  });

  it("shows a failure on its own card and clears it on the next try", async () => {
    const { host } = fakeHost(listing([agent("a"), agent("b")]));
    vi.mocked(host.install).mockRejectedValueOnce(new Error("The download does not match"));
    const store = new AgentRegistryStore(host);
    await store.load();
    const [a, b] = store.getState().agents as [RegistryAgent, RegistryAgent];
    await store.install(a);
    expect(store.getState().failures).toEqual({ a: "The download does not match" });
    expect(store.getState().pending).toEqual({});
    await store.install(b);
    expect(store.getState().failures).toEqual({ a: "The download does not match" });
    await store.install(a);
    expect(store.getState().failures).toEqual({});
  });

  it("expires each agent failure separately from the latest installation notice", async () => {
    const { host } = fakeHost(listing([agent("a"), agent("b")]));
    vi.mocked(host.install).mockRejectedValueOnce(new Error("Download failed"));
    const store = new AgentRegistryStore(host);
    vi.useFakeTimers();
    try {
      await store.load();
      const [a, b] = store.getState().agents as [RegistryAgent, RegistryAgent];
      await store.install(a);
      vi.advanceTimersByTime(3000);
      await store.install(b);
      vi.advanceTimersByTime(2000);
      expect(store.getState().failures).toEqual({});
      expect(store.getState().notice).toContain("installed");
      vi.advanceTimersByTime(3000);
      expect(store.getState().notice).toBe("");
    } finally {
      store.dispose();
      vi.useRealTimers();
    }
  });

  it("ignores a second click while an install is running", async () => {
    const { host } = fakeHost(listing([agent("a")]));
    let finish: (value: InstalledAgent | null) => void = () => undefined;
    vi.mocked(host.install).mockReturnValueOnce(
      new Promise((resolve) => {
        finish = resolve;
      }),
    );
    const store = new AgentRegistryStore(host);
    await store.load();
    const a = store.getState().agents[0] as RegistryAgent;
    const first = store.install(a);
    expect(store.getState().pending).toEqual({ a: "installing" });
    await store.install(a);
    finish(installed("a"));
    await first;
    expect(host.install).toHaveBeenCalledTimes(1);
  });

  it("removes an installation by its id", async () => {
    const { host } = fakeHost(listing([agent("a")], [installed("a")]));
    const store = new AgentRegistryStore(host);
    await store.load();
    await store.uninstall(store.getState().installed[0] as InstalledAgent);
    expect(host.uninstall).toHaveBeenCalledWith("a@1.0.0");
    expect(store.getState().installed).toEqual([]);
    expect(store.getState().notice).toContain("removed");
  });

  it("lets only the latest listing write its result", async () => {
    const { host } = fakeHost(listing([]));
    const resolvers: ((value: AgentRegistryListing) => void)[] = [];
    vi.mocked(host.list).mockImplementation(
      () => new Promise((resolve) => resolvers.push(resolve)),
    );
    const store = new AgentRegistryStore(host);
    const slow = store.load();
    const fast = store.load();
    resolvers[1]?.(listing([agent("new")]));
    await fast;
    resolvers[0]?.(listing([agent("old")]));
    await slow;
    expect(store.getState().agents.map((a) => a.id)).toEqual(["new"]);
  });

  it("writes nothing once disposed", async () => {
    const { host } = fakeHost(listing([agent("a")]));
    const store = new AgentRegistryStore(host);
    const loading = store.load();
    store.dispose();
    await loading;
    expect(store.getState().agents).toEqual([]);
  });
});

describe("agent registry rows", () => {
  const base = {
    loading: false,
    origin: "network" as const,
    refreshError: null,
    query: "",
    pending: {},
    awaiting: {},
    failures: {},
    error: "",
    notice: "",
  };

  it("searches name, id and description, and sorts by name", () => {
    const state = {
      ...base,
      agents: [
        agent("zeta", { name: "Zeta" }),
        agent("alpha", { name: "Alpha", description: "writes Rust" }),
        agent("mid", { name: "Mid" }),
      ],
      installed: [installed("mid")],
    };
    const names = (change: Partial<AgentRegistryState>) =>
      visibleRows({ ...state, ...change }).map((row) => row.agent.name);
    expect(names({})).toEqual(["Alpha", "Mid", "Zeta"]);
    expect(names({ query: "  RUST " })).toEqual(["Alpha"]);
    expect(names({ query: "zeta" })).toEqual(["Zeta"]);
    expect(names({ query: "nothing" })).toEqual([]);
  });

  it("marks an installed agent as updatable when another version is on offer", () => {
    const rows = visibleRows({
      ...base,
      agents: [agent("a", { version: "2.0.0" }), agent("b")],
      installed: [installed("a", "1.0.0"), installed("b", "1.0.0")],
    });
    expect(rows.map((row) => row.updatable)).toEqual([true, false]);
  });

  it("keeps an installed agent the catalog dropped, so it can still be removed", () => {
    const rows = visibleRows({ ...base, agents: [], installed: [installed("gone")] });
    expect(rows).toHaveLength(1);
    expect(rows[0]?.installed?.agentId).toBe("gone");
    expect(rows[0]?.agent.blocked).toContain("No longer");
  });
});

describe("agent registry panel", () => {
  async function mount(initial: AgentRegistryListing) {
    const fake = fakeHost(initial);
    const panel = new AgentRegistryPanel(document, fake.host);
    document.body.append(panel.element);
    await settle();
    return { ...fake, panel };
  }

  it("shows one card per agent with its version, license and install button", async () => {
    const { panel } = await mount(listing([agent("a"), agent("b", { version: "3.1.0" })]));
    expect(cards(panel.element).map((card) => card.getAttribute("aria-label"))).toEqual(["A", "B"]);
    expect(cards(panel.element)[1]?.textContent).toContain("v3.1.0");
    expect(cards(panel.element)[1]?.textContent).toContain("MIT");
    expect(buttons(panel.element, "Install B 3.1.0")).toHaveLength(1);
    panel.destroy();
  });

  it("installs from the card and then offers to remove it", async () => {
    const { panel, host } = await mount(listing([agent("a")]));
    click(panel.element, "Install A 1.0.0");
    const installing = buttons(panel.element, "Install A 1.0.0")[0];
    expect(installing?.getAttribute("aria-busy")).toBe("true");
    expect(installing?.querySelector(".hilo-registry-spinner")).not.toBeNull();
    expect(installing?.textContent).toBe("");
    await settle();
    expect(host.install).toHaveBeenCalledWith("a", "1.0.0");
    expect(buttons(panel.element, "Install A 1.0.0")).toHaveLength(0);
    click(panel.element, "A settings");
    click(panel.element, "Remove A");
    await settle();
    expect(host.uninstall).toHaveBeenCalledWith("a@1.0.0");
    expect(buttons(panel.element, "Install A 1.0.0")).toHaveLength(1);
    panel.destroy();
  });

  it("opens a separate settings page with the account and unlink confirmation", async () => {
    const fake = fakeHost(listing([agent("a")], [installed("a")]));
    const account = {
      status: vi.fn(async () => ({
        preferences: { mode: "auto", provider: null, methodId: null, extraAllowedHosts: [] },
        providers: [{ id: "github", name: "GitHub", keySaved: false }],
        authMethods: [],
        knownProfile: true,
      })),
      setKey: vi.fn(async () => {}),
      save: vi.fn(async () => {}),
      signOut: vi.fn(async () => {}),
    } as unknown as NonNullable<AgentRegistryHost["account"]>;
    const panel = new AgentRegistryPanel(document, { ...fake.host, account });
    document.body.append(panel.element);
    await settle();

    expect(cards(panel.element)[0]?.querySelectorAll("button")).toHaveLength(1);
    expect(buttons(panel.element, "A settings")[0]?.querySelector("svg")).not.toBeNull();
    expect(account.status).not.toHaveBeenCalled();
    click(panel.element, "A settings");
    expect(cards(panel.element)).toHaveLength(1);
    expect(panel.element.querySelector(".hilo-agent-actions")).toBeNull();
    expect(panel.element.textContent).not.toContain("Loading account");
    panel.showCatalog();
    await settle();
    expect(cards(panel.element)).toHaveLength(1);
    click(panel.element, "A settings");
    await settle();
    expect(panel.element.querySelector("h2")?.textContent).toBe("External Agents / A");
    expect(panel.element.querySelector('h2 [aria-current="page"]')?.textContent).toBe("A");
    expect(panel.element.querySelector(".hilo-registry-toolbar")).toBeNull();
    expect(buttons(panel.element, "Account A")).toHaveLength(0);
    expect(panel.element.querySelector('input[aria-label="GitHub API key"]')).not.toBeNull();
    const actions = panel.element.querySelector(".hilo-agent-actions");
    expect(panel.element.querySelector(".hilo-registry-detail")?.lastElementChild).toBe(actions);
    expect(panel.element.querySelector(".hilo-registry-title")).toBeNull();
    expect(
      [...panel.element.querySelectorAll(".hilo-agent-actions button")].map((b) => b.textContent),
    ).toEqual(["Open", "Disconnect", "Remove"]);
    const key = settingsSearch(panel.element, "GitHub API key");
    key.focus();
    await panel.store.load();
    expect(document.activeElement).toBe(key);
    click(panel.element, "Disconnect A");
    expect(panel.element.contains(key)).toBe(true);
    await settle();
    expect(panel.element.querySelector(".hilo-agent-actions")).toBeNull();
    expect(panel.element.querySelector('input[aria-label="GitHub API key"]')).toBeNull();
    expect(account.signOut).not.toHaveBeenCalled();
    const confirm = [
      ...panel.element.querySelectorAll<HTMLButtonElement>(".hilo-agent-account button"),
    ].find((b) => b.textContent === "Disconnect");
    confirm?.click();
    await settle();
    expect(account.signOut).toHaveBeenCalledWith("a");
    panel.destroy();
  });

  it("says why an agent cannot be installed and disables its button", async () => {
    const { panel } = await mount(
      listing([agent("c", { blocked: "The registry publishes no SHA-256 for this download." })]),
    );
    const card = cards(panel.element)[0] as HTMLElement;
    expect(card.textContent).toContain("Cannot be installed here");
    expect(card.textContent).toContain("SHA-256");
    expect(buttons(panel.element, "Install C 1.0.0")[0]?.disabled).toBe(true);
    panel.destroy();
  });

  it("turns the button into Update, with the new version in green, when one is on offer", async () => {
    const { panel, host } = await mount(
      listing([agent("a", { version: "2.0.0" })], [installed("a", "1.0.0")]),
    );
    const card = cards(panel.element)[0] as HTMLElement;
    expect(card.textContent).toContain("v2.0.0");
    const version = card.querySelector(".hilo-registry-version--update") as HTMLElement;
    expect(version.title).toBe("Installed 1.0.0; 2.0.0 is available.");
    expect(buttons(card, "Update A to 2.0.0")).toHaveLength(0);
    click(panel.element, "A settings");
    const actions = panel.element.querySelector(".hilo-agent-actions");
    expect(actions?.querySelector('[role="menu"], svg')).toBeNull();
    expect(actions?.textContent).toContain("1.0.0 → 2.0.0");
    expect(buttons(panel.element, "Remove A")).toHaveLength(1);
    click(panel.element, "Update A to 2.0.0");
    await settle();
    expect(host.install).toHaveBeenCalledWith("a", "2.0.0");
    panel.destroy();
  });

  it("returns to the filtered list with focus on the agent without reloading", async () => {
    const { panel, host } = await mount(listing([agent("a"), agent("b")], [installed("b")]));
    editSearch(settingsSearch(panel.element, "Search agents"), "b");
    click(panel.element, "B settings");
    click(panel.element, "Back to External Agents");
    expect(cards(panel.element)).toHaveLength(1);
    expect(document.activeElement).toBe(buttons(panel.element, "B settings")[0]);
    click(panel.element, "B settings");
    panel.element.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
    expect(panel.element.querySelector("h2")?.textContent).toBe("External Agents");
    expect(host.list).toHaveBeenCalledTimes(1);
    panel.destroy();
  });

  it("searches all agents without installation filters or reloading", async () => {
    const { panel, host } = await mount(
      listing([agent("alpha"), agent("beta")], [installed("beta")]),
    );
    const search = settingsSearch(panel.element, "Search agents");
    expect(panel.element.querySelector(".hilo-registry-filters")).toBeNull();
    expect(cards(panel.element).map((c) => c.dataset.agent)).toEqual(["alpha", "beta"]);
    editSearch(search, "alp");
    expect(cards(panel.element).map((c) => c.dataset.agent)).toEqual(["alpha"]);
    editSearch(search, "zzz");
    expect(panel.element.querySelector(".hilo-registry-empty")?.textContent).toContain(
      "No agents match",
    );
    expect(host.list).toHaveBeenCalledTimes(1);
    panel.destroy();
  });

  it("says when the saved catalog is shown and retries from the network", async () => {
    const { panel, host, set } = await mount(
      listing([agent("a")], [], { origin: "saved", refreshError: "Download failed: offline" }),
    );
    const alert = panel.element.querySelector(".hilo-registry-alert") as HTMLElement;
    expect(alert.hidden).toBe(false);
    expect(alert.textContent).toContain("saved earlier");
    expect(alert.textContent).toContain("Download failed: offline");
    set(listing([agent("a"), agent("b")]));
    (alert.querySelector("button") as HTMLButtonElement).click();
    await settle();
    expect(host.list).toHaveBeenLastCalledWith(true);
    expect(cards(panel.element)).toHaveLength(2);
    expect((panel.element.querySelector(".hilo-registry-alert") as HTMLElement).hidden).toBe(true);
    panel.destroy();
  });

  it("shows a failed install on its card as an alert", async () => {
    const { panel, host } = await mount(listing([agent("a")]));
    vi.mocked(host.install).mockRejectedValueOnce(new Error("npm could not install a@1.0.0: 404"));
    click(panel.element, "Install A 1.0.0");
    await settle();
    const failure = panel.element.querySelector(".hilo-registry-failure") as HTMLElement;
    expect(failure.getAttribute("role")).toBe("alert");
    expect(failure.textContent).toContain("404");
    expect(buttons(panel.element, "Install A 1.0.0")[0]?.disabled).toBe(false);
    panel.destroy();
  });

  it("keeps the keyboard focus on the same button when the cards are rebuilt", async () => {
    const { panel } = await mount(listing([agent("a"), agent("b")]));
    const target = buttons(panel.element, "Install B 1.0.0")[0] as HTMLButtonElement;
    target.focus();
    expect(document.activeElement).toBe(target);
    panel.store.setQuery("");
    await settle();
    const after = buttons(panel.element, "Install B 1.0.0")[0];
    expect(after).not.toBe(target);
    expect(document.activeElement).toBe(after);
    panel.destroy();
  });

  it("folds a long catalog behind Show more, keeping installed agents listed", async () => {
    const many = Array.from({ length: 14 }, (_, index) =>
      agent(`a${String(index).padStart(2, "0")}`),
    );
    const { panel } = await mount(listing(many, [installed("a13")]));
    expect(cards(panel.element)).toHaveLength(11);
    const more = panel.element.querySelector<HTMLButtonElement>(".hilo-registry-more");
    expect(more?.textContent).toBe("Show 3 more");
    more?.click();
    expect(cards(panel.element)).toHaveLength(14);
    panel.destroy();
  });

  it("renders hostile catalog text as text, never as markup", async () => {
    const { panel } = await mount(
      listing([
        agent("x", {
          name: "<img src=x onerror=alert(1)>",
          description: "<script>attack()</script>",
          blocked: "<b>bold</b>",
        }),
      ]),
    );
    expect(
      panel.element.querySelector(".hilo-registry-list")?.querySelector("img, script, b"),
    ).toBeNull();
    expect(cards(panel.element)[0]?.querySelector("h3")?.title).toBe("<script>attack()</script>");
    panel.destroy();
  });
});

describe("settings page", () => {
  function mount() {
    localStorage.clear();
    const fake = fakeHost(listing([agent("a")]));
    const root = document.createElement("div");
    document.body.append(root);
    const page = new SettingsPage(document, { agentRegistry: fake.host });
    root.append(page.element);
    page.show();
    return {
      ...fake,
      root,
      page,
      cleanup: () => {
        page.destroy();
        root.remove();
      },
    };
  }

  it("shows the sidebar with General first, then Appearance, Agents and External Agents", async () => {
    const { root, page, cleanup } = mount();
    await settle();
    const labels = [...root.querySelectorAll(".hilo-settings-nav-label")];
    expect(labels.map((l) => l.textContent)).toEqual([
      "General",
      "Appearance",
      "Agents",
      "Code Intelligence",
      "Terminal",
      "Keyboard Shortcuts",
      "Source Control",
      "Cloud",
      "External Agents",
    ]);
    expect(root.querySelector(".hilo-settings-subnav")).toBeNull();
    expect(root.querySelector("[aria-expanded]:not([aria-haspopup])")).toBeNull();
    expect(root.querySelector(".hilo-general")).not.toBeNull();
    page.showExternalAgents();
    await settle();
    expect(root.querySelector(".hilo-registry")).not.toBeNull();
    expect(cards(root).map((c) => c.dataset.agent)).toEqual(["a"]);
    cleanup();
  });

  it("searches the sidebar and reports when nothing matches", async () => {
    const { root, page, cleanup } = mount();
    page.showExternalAgents();
    await settle();
    const search = settingsSearch(root);
    editSearch(search, "registry");
    expect(root.querySelector(".hilo-registry")).not.toBeNull();
    editSearch(search, "xyzxyz");
    expect(root.querySelector(".hilo-registry")).toBeNull();
    expect(root.querySelector('[role="status"]')?.textContent).toContain("No settings found");
    search.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    expect(search.value).toBe("");
    expect(root.querySelector(".hilo-registry")).not.toBeNull();
    editSearch(search, "xyzxyz");
    const clear = root.querySelector<HTMLButtonElement>(".hilo-settings-empty button");
    clear?.click();
    expect(search.value).toBe("");
    expect(document.activeElement).toBe(search);
    cleanup();
  });

  it("opens on General with nothing focused", () => {
    const { root, page, cleanup } = mount();
    page.showExternalAgents();
    (document.activeElement as HTMLElement | null)?.blur();
    page.showGeneral();
    expect(root.querySelector(".hilo-general")).not.toBeNull();
    expect(document.activeElement).toBe(document.body);
    cleanup();
  });

  it("keeps the registry and pending operations alive when hidden and shown again", async () => {
    const { root, page, host, cleanup } = mount();
    page.showExternalAgents();
    await settle();
    const registry = root.querySelector(".hilo-registry");
    click(root, "Install A 1.0.0");
    page.hide();
    page.show();
    await settle();
    expect(root.querySelector(".hilo-registry")).toBe(registry);
    expect(host.install).toHaveBeenCalledWith("a", "1.0.0");
    expect(buttons(root, "A settings")).toHaveLength(1);
    cleanup();
  });
});

describe("settings tab in the cockpit", () => {
  function mount(registry?: AgentRegistryHost, openSettingsWindow?: () => Promise<void>) {
    const root = document.createElement("div");
    document.body.append(root);
    const stores = createCockpitStoreBundle();
    const editor = new HiloEditorView({
      initialDocumentId: "src/file.ts",
      initialContent: "const a = 1;",
      ipcChannel: new InMemoryBinaryHostBridge(),
    });
    const cockpit = new CockpitDomController({
      rootContainer: root,
      stores,
      editorView: editor,
      ...(registry ? { agentRegistryHost: registry } : {}),
      ...(openSettingsWindow ? { openSettingsWindow } : {}),
    });
    return {
      root,
      stores,
      editor,
      cleanup: () => {
        cockpit.destroy();
        editor.destroy();
        root.remove();
      },
    };
  }

  it("has no mode selector in the activity bar; the Settings mode drives the workspace", () => {
    localStorage.clear();
    const { root, stores, cleanup } = mount();
    expect(root.querySelector(".hilo-zone-1-activity-bar select")).toBeNull();
    // With nothing saved, Settings starts from the mode the workspace already uses.
    expect(readWorkMode(document)).toBe(stores.activityStore.getState().activePersona);

    saveWorkMode(document, "Data");
    expect(stores.activityStore.getState().activePersona).toBe("Data");
    // Another window (the desktop Settings window) reaches it through a storage event.
    window.dispatchEvent(new StorageEvent("storage", { key: WORK_MODE_KEY, newValue: "Learn" }));
    expect(stores.activityStore.getState().activePersona).toBe("Learn");
    cleanup();

    saveWorkMode(document, "Infrastructure", false);
    const next = mount();
    expect(next.stores.activityStore.getState().activePersona).toBe("Infrastructure");
    next.cleanup();
    saveWorkMode(document, "Create");
    expect(next.stores.activityStore.getState().activePersona).toBe("Infrastructure");
    localStorage.clear();
  });

  it("offers no Settings button without a registry host", () => {
    const { root, cleanup } = mount();
    expect(root.querySelector(".hilo-settings-btn")).toBeNull();
    document.dispatchEvent(new KeyboardEvent("keydown", { key: ",", metaKey: true }));
    expect(root.querySelector(".hilo-settings-page")).toBeNull();
    cleanup();
  });

  it("opens the host window from the gear and shortcut without adding a workspace tab", async () => {
    const { host } = fakeHost(listing([agent("a")]));
    const openSettingsWindow = vi.fn(async () => {});
    const { root, editor, cleanup } = mount(host, openSettingsWindow);
    const instance = editor.getEditorView();
    (root.querySelector(".hilo-settings-btn") as HTMLButtonElement).click();
    document.dispatchEvent(
      new KeyboardEvent("keydown", { key: ",", metaKey: true, bubbles: true }),
    );
    await settle();
    expect(openSettingsWindow).toHaveBeenCalledTimes(2);
    expect(root.querySelector('[data-view="settings"]')).toBeNull();
    expect((root.querySelector(".hilo-settings-page") as HTMLElement).hidden).toBe(true);
    expect(editor.getEditorView()).toBe(instance);
    expect(editor.getStoreSnapshot().mountCount).toBe(1);
    cleanup();
  });

  it("opens a single closable tab, switches back to sessions and preserves the editor", () => {
    const { host } = fakeHost(listing([agent("a")]));
    const { root, stores, editor, cleanup } = mount(host);
    const instance = editor.getEditorView();
    const parent = instance.dom.parentElement;
    const updates = stores.inspectorStore.getUpdateCount();
    const open = () => (root.querySelector(".hilo-settings-btn") as HTMLButtonElement).click();
    open();
    open();
    expect(stores.inspectorStore.getUpdateCount()).toBe(updates);
    const page = root.querySelector<HTMLElement>(".hilo-settings-page") as HTMLElement;
    expect(page.hidden).toBe(false);
    expect(root.querySelectorAll('[data-view="settings"]')).toHaveLength(1);
    expect(root.querySelector('[data-view="settings"]')?.getAttribute("aria-selected")).toBe(
      "true",
    );
    expect(page.getAttribute("role")).not.toBe("dialog");
    (root.querySelector('[role="tab"][data-chat-id]:not([data-view])') as HTMLElement).click();
    expect(page.hidden).toBe(true);
    expect(root.querySelector('[data-view="settings"]')).not.toBeNull();
    document.dispatchEvent(
      new KeyboardEvent("keydown", { key: ",", metaKey: true, bubbles: true }),
    );
    expect(page.hidden).toBe(false);
    (root.querySelector('[data-view="settings"] button') as HTMLButtonElement).click();
    expect(page.hidden).toBe(true);
    expect(root.querySelector('[data-view="settings"]')).toBeNull();
    expect(editor.getEditorView()).toBe(instance);
    expect(instance.dom.parentElement).toBe(parent);
    expect(editor.getStoreSnapshot().mountCount).toBe(1);
    cleanup();
  });
});

describe("agent logos", () => {
  it("bundles only inert, monochrome markup", async () => {
    const { AGENT_ICONS } = await import("../../src/settings/agents/agent-icons.js");
    expect(Object.keys(AGENT_ICONS).length).toBeGreaterThan(10);
    for (const [id, svg] of Object.entries(AGENT_ICONS)) {
      expect(svg.startsWith("<svg"), id).toBe(true);
      expect(svg, id).not.toMatch(/<script|<image|<style|<foreignObject|<use|href|on\w+=|url\(/i);
    }
  });

  it("draws the logo of a known agent and the first letter of an unknown one", async () => {
    const { agentMark } = await import("../../src/settings/agents/agent-marks.js");
    expect(agentMark(document, "codex-acp", "Codex").querySelector("svg")).not.toBeNull();
    const letter = agentMark(document, "brand-new-agent", "Zed");
    expect(letter.querySelector("svg")).toBeNull();
    expect(letter.textContent).toBe("Z");
  });
});

describe("hidden agents", () => {
  it("leaves out little-used agents unless they are installed", () => {
    const state = {
      ...new AgentRegistryStore(fakeHost(listing([])).host).getState(),
      agents: [agent("opencode"), agent("goose"), agent("gitlab-duo"), agent("sigit")],
      installed: [
        { id: "i1", agentId: "sigit", name: "Sigit", version: "1.0.0", distribution: "npm" },
      ],
    };
    expect(visibleRows(state).map((row) => row.agent.id)).toEqual(["opencode", "sigit"]);
  });
});

describe("registry status badges and diagnostic redaction", () => {
  it("shows installed/update/blocked badges, updates the catalog summary, and redacts secrets in failures", async () => {
    const fake = fakeHost(
      listing(
        [
          agent("claude", { name: "Claude Code", version: "2.0.0" }),
          agent("codex", { name: "Codex", version: "1.0.0" }),
          agent("blocked-agent", { name: "Blocked", blocked: "Missing SHA-256" }),
        ],
        [installed("claude", "1.0.0"), installed("codex", "1.0.0")],
        {
          origin: "saved",
          refreshError: "401 from https://user:ghp_secret1234567890abcdef@registry.example",
        },
      ),
    );
    vi.mocked(fake.host.install).mockRejectedValueOnce(
      new Error("npm error: token=sk-ant-leakedtoken1234567890"),
    );

    const panel = new AgentRegistryPanel(document, fake.host);
    await settle();

    const intro = panel.element.querySelector(".hilo-registry-intro");
    expect(intro?.getAttribute("aria-live")).toBe("polite");
    expect(intro?.textContent).toContain("2 agents installed · 1 update available");
    expect(panel.element.textContent).not.toContain("ghp_secret1234567890abcdef");
    expect(panel.element.querySelector(".hilo-registry-alert")?.textContent).toContain(
      "[REDACTED]",
    );

    const byId = (id: string) =>
      panel.element.querySelector<HTMLElement>(`.hilo-registry-card[data-agent="${id}"]`);
    expect(byId("claude")?.querySelector(".hilo-registry-badge")?.textContent).toBe(
      "Update available",
    );
    expect(byId("codex")?.querySelector(".hilo-registry-badge")?.textContent).toBe("Installed");
    expect(byId("blocked-agent")?.querySelector(".hilo-registry-badge")?.textContent).toBe(
      "Unavailable",
    );

    await panel.store.install(
      panel.store.getState().agents.find((item) => item.id === "claude") as RegistryAgent,
    );
    await settle();
    expect(byId("claude")?.querySelector(".hilo-registry-badge")?.textContent).toBe("Error");
    expect(byId("claude")?.textContent).toContain("[REDACTED]");
    expect(panel.element.textContent).not.toContain("sk-ant-leakedtoken1234567890");

    panel.destroy();
  });
});
