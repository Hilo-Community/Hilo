import { redactDiagnosticText } from "../../agent/tools/diagnostics.js";
import { TOOL_CHEVRON_ICON } from "../../theme/icons.js";
import { UI_STRINGS, uiText } from "../../ui/ui-strings.js";
import { textField } from "../controls.js";
import { AgentAccountPanel, AgentUnlinkPanel } from "./agent-account-panel.js";
import { SPINNER_ICON, agentMark } from "./agent-marks.js";
import {
  type AgentRegistryHost,
  AgentRegistryStore,
  type InstalledAgent,
  type RegistryRow,
  visibleRows,
} from "./agent-registry.js";

/** Agents listed before "Show more"; installed ones are always listed. */
const FIRST_ROWS = 10;
const REFRESH_ICON =
  '<svg aria-hidden="true" width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><path d="M20 12a8 8 0 1 1-2.5-5.8M18 3v4h-4"/></svg>';

/**
 * The ACP registry of the Settings screen: search and one row per agent with its
 * install, update and remove buttons. It never touches the editor.
 */
export class AgentRegistryPanel {
  readonly element: HTMLElement;
  readonly store: AgentRegistryStore;
  private readonly unsubscribe: () => void;
  private readonly search: HTMLInputElement;
  private readonly intro: HTMLElement;
  private readonly status: HTMLElement;
  private readonly refresh: HTMLButtonElement;
  private readonly alert: HTMLElement;
  private readonly list: HTMLElement;
  private readonly more: HTMLButtonElement;
  private showAll = false;
  private activated = false;
  private readonly catalog: HTMLElement;
  private selectedId: string | null = null;
  private catalogScroll = 0;
  private cancelOpening: (() => void) | undefined;
  private openingId: string | null = null;
  private account: AgentAccountPanel | AgentUnlinkPanel | null = null;
  private installationId: string | null = null;
  private preparing: AgentAccountPanel | AgentUnlinkPanel | null = null;
  constructor(
    doc: Document,
    private readonly host: AgentRegistryHost,
    store = new AgentRegistryStore(host),
    private readonly onEnterSettings?: () => void,
    preloadOnly = false,
  ) {
    this.store = store;
    const text = UI_STRINGS.settings;
    this.element = doc.createElement("section");
    this.element.className = "hilo-registry";
    this.element.setAttribute("aria-label", text.registryTitle);

    const title = doc.createElement("h2");
    title.textContent = "External Agents";
    this.intro = doc.createElement("p");
    this.intro.className = "hilo-registry-intro";
    this.intro.setAttribute("aria-live", "polite");
    const toolbar = doc.createElement("div");
    toolbar.className = "hilo-registry-toolbar";
    const searchField = textField(doc, {
      placeholder: text.searchPlaceholder,
      ariaLabel: text.search,
      search: true,
      className: "hilo-registry-search",
      onChange: (query) => store.setQuery(query),
    });
    this.search = searchField.input;
    const searchBox = searchField.element;
    const refresh = doc.createElement("button");
    this.refresh = refresh;
    refresh.type = "button";
    refresh.className = "hilo-registry-refresh";
    refresh.innerHTML = REFRESH_ICON;
    refresh.setAttribute("aria-label", "Refresh the registry");
    refresh.title = "Refresh the registry";
    refresh.addEventListener("click", () => void store.load(true));
    toolbar.append(searchBox, refresh);

    this.status = doc.createElement("p");
    this.status.className = "hilo-registry-status";
    this.status.setAttribute("role", "status");
    this.alert = doc.createElement("div");
    this.alert.className = "hilo-registry-alert";
    this.alert.setAttribute("role", "alert");
    this.list = doc.createElement("div");
    this.list.className = "hilo-registry-list";

    const box = doc.createElement("div");
    box.className = "hilo-registry-box";
    box.append(toolbar, this.alert, this.status, this.list);
    this.more = doc.createElement("button");
    this.more.type = "button";
    this.more.className = "hilo-registry-more";
    this.more.addEventListener("click", () => {
      this.showAll = true;
      this.render();
    });
    this.catalog = doc.createElement("div");
    this.catalog.append(title, this.intro, box, this.more);
    this.element.append(this.catalog);
    this.element.addEventListener("keydown", (event) => {
      if (event.key !== "Escape" || (!this.selectedId && !this.cancelOpening) || event.isComposing)
        return;
      event.stopPropagation();
      if (this.account instanceof AgentUnlinkPanel) this.closeUnlink();
      else this.showCatalog();
    });
    this.unsubscribe = store.subscribe((state, previous) => {
      // A background refresh must not swallow a click on a cached installation.
      if (
        this.cancelOpening &&
        state.query === previous.query &&
        state.pending === previous.pending
      ) {
        if (state.installed.some((item) => item.id === this.openingId)) return;
      }
      this.render();
    });
    this.render();
    if (preloadOnly) void store.preloadLocal();
    else this.activate();
  }

  activate(): void {
    if (this.activated) return;
    this.activated = true;
    void this.store.load(true);
  }

  private button(
    label: string,
    ariaLabel: string,
    key: string,
    click: () => void,
    options: {
      disabled: boolean;
      primary?: boolean;
      icon?: string;
      ghost?: boolean;
      busy?: boolean;
    },
  ): HTMLButtonElement {
    const button = this.element.ownerDocument.createElement("button");
    button.type = "button";
    // The icon is a constant of this app (agent-marks.ts), never agent-supplied text.
    if (options.icon) button.insertAdjacentHTML("afterbegin", options.icon);
    // A running install, update or removal: a spinner in place of the icon.
    if (options.busy) button.setAttribute("aria-busy", "true");
    // A running operation shows only the spinner, so the button keeps its width.
    if (options.busy) button.title = label;
    else button.append(label);
    if (options.ghost) button.classList.add("hilo-registry-ghost");
    button.setAttribute("aria-label", ariaLabel);
    button.dataset.key = key;
    button.disabled = options.disabled;
    if (options.primary) button.classList.add("hilo-registry-primary");
    button.addEventListener("click", click);
    return button;
  }

  private card(row: RegistryRow): HTMLElement {
    const doc = this.element.ownerDocument;
    const state = this.store.getState();
    const text = UI_STRINGS.settings;
    const { agent, installed, updatable } = row;
    const pending = state.pending[agent.id];

    const card = doc.createElement("article");
    card.className = "hilo-registry-card";
    card.setAttribute("aria-label", agent.name);
    card.dataset.agent = agent.id;
    card.dataset.installed = String(installed !== null);
    const failure = state.failures[agent.id];
    const cardStatus =
      pending === "installing"
        ? { key: "installing", label: "Installing" }
        : pending === "removing"
          ? { key: "removing", label: "Removing" }
          : failure
            ? { key: "error", label: "Error" }
            : updatable && installed
              ? { key: "update", label: "Update available" }
              : installed
                ? { key: "installed", label: "Installed" }
                : agent.blocked
                  ? { key: "blocked", label: "Unavailable" }
                  : null;
    card.dataset.status = cardStatus?.key ?? "available";

    const heading = doc.createElement("div");
    heading.className = "hilo-registry-title";
    // Name and version are one line of text: "Claude Agent v0.107.0".
    const name = doc.createElement("h3");
    const version = doc.createElement("span");
    version.className = "hilo-registry-version";
    version.textContent = uiText.agentVersion(installed?.version ?? agent.version);
    if (updatable && installed) {
      // The catalog highlights the version available on the settings page.
      version.textContent = uiText.agentVersion(agent.version);
      version.classList.add("hilo-registry-version--update");
      version.title = uiText.agentUpdateAvailable(installed.version, agent.version);
    }
    name.append(`${agent.name} `, version);
    heading.append(agentMark(doc, agent.id, agent.name), name);
    if (cardStatus) {
      const badge = doc.createElement("span");
      badge.className = "hilo-registry-badge";
      badge.dataset.status = cardStatus.key;
      badge.textContent = cardStatus.label;
      heading.append(badge);
    }
    if (agent.license) {
      const license = doc.createElement("span");
      license.className = "hilo-registry-license";
      license.textContent = agent.license;
      heading.append(license);
    }
    card.append(heading);

    // The description is not drawn; hovering the name still shows it.
    name.title = agent.description;

    // A blocked agent that is not installed says why; one that is installed can still be removed.
    if (agent.blocked) {
      const blocked = doc.createElement("p");
      blocked.className = "hilo-registry-blocked";
      blocked.textContent = `${text.notInstallable}: ${agent.blocked}`;
      card.append(blocked);
    }
    if (failure) {
      const error = doc.createElement("p");
      error.className = "hilo-registry-failure";
      error.setAttribute("role", "alert");
      error.textContent = redactDiagnosticText(failure);
      card.append(error);
    }

    const actions = doc.createElement("div");
    actions.className = "hilo-registry-actions";
    const busy = pending !== undefined;
    if (installed) {
      const arrow = this.button(
        busy ? (pending === "removing" ? text.removing : text.installing) : "",
        `${agent.name} settings`,
        `${agent.id}:settings`,
        () => void this.openSettings(installed, arrow),
        { disabled: busy, busy, icon: busy ? SPINNER_ICON : TOOL_CHEVRON_ICON },
      );
      arrow.className = "hilo-registry-settings-link";
      actions.append(arrow);
    } else {
      actions.append(
        this.button(
          pending === "installing" ? text.installing : text.install,
          uiText.installAgent(agent.name, agent.version),
          `${agent.id}:install`,
          () => void this.store.install(agent),
          {
            disabled: busy || agent.blocked !== null,
            primary: true,
            // No icon at rest; a spinner while it runs.
            ...(pending === "installing" ? { icon: SPINNER_ICON, busy: true } : {}),
          },
        ),
      );
    }
    card.append(actions);
    return card;
  }

  private agentActions(row: RegistryRow, installed: InstalledAgent): HTMLElement {
    const doc = this.element.ownerDocument;
    const { agent, updatable } = row;
    const state = this.store.getState();
    const text = UI_STRINGS.settings;
    const pending = state.pending[agent.id];
    const busy = pending !== undefined;
    const card = doc.createElement("section");
    card.className = "hilo-general-card hilo-agent-actions";
    card.setAttribute("aria-label", "Agent actions");
    const addRow = (label: string, button: HTMLButtonElement) => {
      const line = doc.createElement("div");
      line.className = "hilo-general-row hilo-registry-actions";
      line.append(label, button);
      card.append(line);
    };
    addRow(
      "New chat",
      this.button(
        text.openAgent,
        uiText.openAgent(installed.name),
        `${agent.id}:open`,
        () => void this.store.open(installed),
        { disabled: busy },
      ),
    );
    if (updatable && !agent.blocked) {
      addRow(
        `Version ${installed.version} → ${agent.version}`,
        this.button(
          pending === "installing" ? text.installing : text.update,
          uiText.updateAgent(agent.name, agent.version),
          `${agent.id}:install`,
          () => void this.store.install(agent),
          {
            disabled: busy,
            ...(pending === "installing" ? { icon: SPINNER_ICON, busy: true } : {}),
          },
        ),
      );
    }
    const accountHost = this.host.account;
    if (accountHost) {
      addRow(
        "Account",
        this.button(
          text.unlink,
          uiText.unlinkAgent(installed.name),
          `${agent.id}:unlink`,
          () => {
            const close = () => this.closeUnlink();
            void this.swapAccount(new AgentUnlinkPanel(doc, accountHost, installed, close, close));
          },
          { disabled: busy },
        ),
      );
    }
    addRow(
      "Installation",
      this.button(
        pending === "removing" ? text.removing : text.remove,
        uiText.removeAgent(agent.name),
        `${agent.id}:remove`,
        () => void this.store.uninstall(installed),
        {
          disabled: busy,
          ghost: true,
          ...(pending === "removing" ? { icon: SPINNER_ICON, busy: true } : {}),
        },
      ),
    );
    return card;
  }

  private async openSettings(installed: InstalledAgent, arrow: HTMLButtonElement): Promise<void> {
    this.cancelOpening?.();
    this.onEnterSettings?.();
    if (this.host.account) {
      // Prepare the account off-screen so the actions never flash above the provider fields.
      const panel = new AgentAccountPanel(this.element.ownerDocument, this.host.account, installed);
      const spinner = setTimeout(() => {
        arrow.innerHTML = SPINNER_ICON;
      }, 180);
      arrow.setAttribute("aria-busy", "true");
      const cancel = () => {
        clearTimeout(spinner);
        arrow.removeAttribute("aria-busy");
        arrow.innerHTML = TOOL_CHEVRON_ICON;
        panel.dispose();
        this.openingId = null;
        this.cancelOpening = undefined;
      };
      this.openingId = installed.id;
      this.cancelOpening = cancel;
      await panel.readyToDisplay;
      if (this.cancelOpening !== cancel) return;
      clearTimeout(spinner);
      this.openingId = null;
      this.cancelOpening = undefined;
      this.account = panel;
      this.installationId = installed.id;
    }
    const scroller = this.element.closest(".hilo-settings-main");
    this.catalogScroll = scroller?.scrollTop ?? 0;
    this.selectedId = installed.agentId;
    this.render();
    if (scroller) scroller.scrollTop = 0;
    this.element.querySelector<HTMLElement>("h2")?.focus({ preventScroll: true });
  }

  // Keep the current view in place until the replacement (including errors) is ready.
  private async swapAccount(next: AgentAccountPanel | AgentUnlinkPanel): Promise<void> {
    this.preparing?.dispose();
    this.preparing = next;
    const detail = this.element.querySelector<HTMLElement>(".hilo-registry-detail");
    if (detail) detail.inert = true;
    await next.readyToDisplay;
    if (this.preparing !== next) return;
    this.preparing = null;
    if (detail) detail.inert = false;
    this.account?.dispose();
    this.account = next;
    this.render();
    if (next instanceof AgentUnlinkPanel) {
      next.element.tabIndex = -1;
      next.element.focus();
    } else {
      this.element
        .querySelector<HTMLButtonElement>('[data-key$=":unlink"]')
        ?.focus({ preventScroll: true });
    }
  }

  private closeUnlink(): void {
    const row = visibleRows(this.store.getState()).find(
      (item) => item.agent.id === this.selectedId,
    );
    if (!row?.installed || !this.host.account) return;
    void this.swapAccount(
      new AgentAccountPanel(this.element.ownerDocument, this.host.account, row.installed),
    );
  }

  private disposeAccount(): void {
    this.preparing?.dispose();
    this.preparing = null;
    this.account?.dispose();
    this.account = null;
    this.installationId = null;
  }

  showCatalog(): void {
    const opening = this.cancelOpening;
    opening?.();
    if (!this.selectedId) {
      if (opening) this.render();
      return;
    }
    const id = this.selectedId;
    this.selectedId = null;
    this.disposeAccount();
    this.element.replaceChildren(this.catalog);
    this.render();
    const scroller = this.element.closest(".hilo-settings-main");
    if (scroller) scroller.scrollTop = this.catalogScroll;
    const target = [...this.list.querySelectorAll<HTMLElement>("[data-agent]")].find(
      (card) => card.dataset.agent === id,
    );
    target?.querySelector("button")?.focus({ preventScroll: true });
  }

  private renderSettings(row: RegistryRow, installed: InstalledAgent): void {
    const doc = this.element.ownerDocument;
    let box = this.element.querySelector<HTMLElement>(".hilo-registry-detail");
    if (!box) {
      const title = doc.createElement("h2");
      title.className = "hilo-registry-path";
      title.tabIndex = -1;
      const back = doc.createElement("button");
      back.type = "button";
      back.textContent = "External Agents";
      back.setAttribute("aria-label", "Back to External Agents");
      back.addEventListener("click", () => this.showCatalog());
      const name = doc.createElement("span");
      name.textContent = row.agent.name;
      name.setAttribute("aria-current", "page");
      title.append(back, " / ", name);
      box = doc.createElement("div");
      box.className = "hilo-registry-box hilo-registry-detail";
      this.element.replaceChildren(title, box);
    }
    if (this.host.account) {
      if (this.installationId !== installed.id) {
        this.installationId = installed.id;
        void this.swapAccount(new AgentAccountPanel(doc, this.host.account, installed));
      }
      if (this.account && this.account.element.parentElement !== box)
        box.prepend(this.account.element);
    }
    for (const child of [...box.children]) {
      if (child !== this.account?.element) child.remove();
    }
    if (!(this.account instanceof AgentUnlinkPanel)) {
      box.append(this.agentActions(row, installed));
      const failure = this.store.getState().failures[row.agent.id];
      if (failure || row.agent.blocked) {
        const message = doc.createElement("p");
        message.className = failure ? "hilo-registry-failure" : "hilo-registry-blocked";
        message.setAttribute("role", "alert");
        message.textContent = failure
          ? redactDiagnosticText(failure)
          : `${UI_STRINGS.settings.notInstallable}: ${row.agent.blocked}`;
        box.append(message);
      }
    }
  }

  private render(): void {
    const state = this.store.getState();
    const text = UI_STRINGS.settings;
    const doc = this.element.ownerDocument;
    // Buttons are rebuilt on every change: put the keyboard focus back on the same one.
    const focused =
      doc.activeElement instanceof HTMLElement ? doc.activeElement.dataset.key : undefined;

    const alert: Node[] = [];
    if (state.error) {
      alert.push(doc.createTextNode(redactDiagnosticText(state.error)), this.retryButton());
    } else if (state.origin === "saved") {
      const note = doc.createElement("span");
      note.textContent = state.refreshError
        ? `${text.savedCatalog} (${redactDiagnosticText(state.refreshError)})`
        : text.savedCatalog;
      alert.push(note, this.retryButton());
    }
    this.alert.replaceChildren(...alert);
    this.alert.hidden = alert.length === 0;
    this.status.textContent = state.loading ? text.loading : state.notice;
    this.refresh.setAttribute("aria-busy", String(state.loading));

    const rows = visibleRows(state);
    const installedCount = state.installed.length;
    const updateCount = rows.filter((item) => item.installed !== null && item.updatable).length;
    if (state.loading && state.agents.length === 0 && installedCount === 0) {
      this.intro.textContent = "Loading ACP agent catalog…";
    } else if (installedCount > 0) {
      const updateSuffix =
        updateCount > 0
          ? ` · ${updateCount} ${updateCount === 1 ? "update" : "updates"} available`
          : "";
      this.intro.textContent = `${installedCount} ${installedCount === 1 ? "agent" : "agents"} installed${updateSuffix} — select an installed agent to configure credentials or launch a sandboxed chat.`;
    } else {
      this.intro.textContent =
        "Install a supported ACP agent below, then open its settings to configure provider credentials or sign in.";
    }
    if (this.selectedId) {
      const row = rows.find((item) => item.agent.id === this.selectedId);
      if (!row?.installed) this.showCatalog();
      else this.renderSettings(row, row.installed);
      return;
    }
    // A changed search or catalog replaces the initiating row.
    this.cancelOpening?.();
    // The full list is long: a search shows everything it matches.
    const folded = !this.showAll && !state.query;
    const listed = folded
      ? rows.filter((row, index) => index < FIRST_ROWS || row.installed !== null)
      : rows;
    const hidden = rows.length - listed.length;
    this.more.hidden = hidden === 0;
    this.more.textContent = `Show ${hidden} more`;
    const children: Node[] = listed.map((row) => this.card(row));
    if (!state.loading && rows.length === 0 && !state.error) {
      const empty = doc.createElement("p");
      empty.className = "hilo-registry-empty";
      empty.textContent = state.query ? text.emptySearch : text.emptyAll;
      children.push(empty);
    }
    this.list.replaceChildren(...children);
    this.list.setAttribute("aria-busy", String(state.loading));
    if (focused) {
      for (const candidate of this.list.querySelectorAll<HTMLElement>("[data-key]")) {
        if (candidate.dataset.key === focused && !(candidate as HTMLButtonElement).disabled) {
          candidate.focus({ preventScroll: true });
          break;
        }
      }
    }
  }

  private retryButton(): HTMLButtonElement {
    const button = this.element.ownerDocument.createElement("button");
    button.type = "button";
    button.textContent = UI_STRINGS.settings.retry;
    button.addEventListener("click", () => void this.store.load(true));
    return button;
  }

  focusSearch(): void {
    this.showCatalog();
    this.search.focus();
  }

  destroy(): void {
    this.cancelOpening?.();
    this.disposeAccount();
    this.unsubscribe();
    this.store.dispose();
    this.element.remove();
  }
}
