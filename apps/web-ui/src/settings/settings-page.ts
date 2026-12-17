import { browserStorage } from "../stores/preferences/ui-preferences.js";
import type { UiPreferences } from "../stores/preferences/ui-preferences.js";
import { type ThinScrollbar, attachThinScrollbar } from "../ui/thin-scrollbar.js";
import { AgentRegistryPanel } from "./agents/agent-registry-panel.js";
import type { AgentRegistryHost } from "./agents/agent-registry.js";
import { AgentsPanel } from "./agents/agents-panel.js";
import { textField } from "./controls.js";
import { AppearancePanel } from "./panels/appearance-panel.js";
import { type CloudHost, CloudPanel } from "./panels/cloud-panel.js";
import { CodePanel } from "./panels/code-panel.js";
import { GeneralPanel } from "./panels/general-panel.js";
import {
  type InlineCompletionHost,
  InlineCompletionPanel,
} from "./panels/inline-completion-panel.js";
import { ShortcutsPanel } from "./panels/shortcuts-panel.js";
import { SourceControlPanel } from "./panels/source-control-panel.js";
import { TerminalPanel } from "./panels/terminal-panel.js";
import { SETTINGS_SECTIONS, type SettingsSectionId } from "./settings-content.js";

const SECTION_KEY = "hilo.settings.section.v1";

/** The Settings screen. Hiding it never removes or reparents the singleton code editor. */
export class SettingsPage {
  readonly element: HTMLElement;
  private readonly search: HTMLInputElement;
  private readonly nav: HTMLElement;
  /** The scroller of the content (its native scrollbar is hidden; a thin one is drawn). */
  private readonly scroller: HTMLElement;
  /** Stable child of the scroller: what is rendered goes here, so its size can be observed. */
  private readonly main: HTMLElement;
  private readonly scrollbars: ThinScrollbar[] = [];
  private active: SettingsSectionId = SETTINGS_SECTIONS[0].id;
  private panel: AgentRegistryPanel | null = null;
  private completionPanel: InlineCompletionPanel | null = null;
  private appearancePanel: AppearancePanel | null = null;
  private generalPanel: GeneralPanel | null = null;
  private agentsPanel: AgentsPanel | null = null;
  private codePanel: CodePanel | null = null;
  private terminalPanel: TerminalPanel | null = null;
  private shortcutsPanel: ShortcutsPanel | null = null;
  private cloudPanel: CloudPanel | null = null;
  private sourcePanel: SourceControlPanel | null = null;

  constructor(
    private readonly doc: Document,
    private readonly options: {
      cloudHost?: CloudHost;
      agentRegistry: AgentRegistryHost;
      inlineCompletion?: InlineCompletionHost;
      preferences?: UiPreferences;
    },
  ) {
    try {
      const saved = browserStorage(doc)?.getItem(SECTION_KEY);
      this.active = SETTINGS_SECTIONS.find((s) => s.id === saved)?.id ?? this.active;
    } catch {
      /* Use the first category when storage is unavailable. */
    }
    this.element = doc.createElement("section");
    this.element.className = "hilo-settings-page";
    this.element.setAttribute("aria-label", "Settings");
    this.element.hidden = true;
    const aside = doc.createElement("aside");
    aside.className = "hilo-settings-navigation";
    const searchBox = textField(doc, {
      placeholder: "Search settings…",
      ariaLabel: "Search settings",
      search: true,
      className: "hilo-settings-search",
      onChange: () => this.render(),
    });
    this.search = searchBox.input;
    this.nav = doc.createElement("nav");
    this.nav.className = "hilo-settings-categories";
    this.nav.setAttribute("aria-label", "Settings sections");
    const navViewport = doc.createElement("div");
    navViewport.className = "hilo-settings-viewport hilo-settings-viewport--nav";
    navViewport.append(this.nav);
    aside.append(searchBox.element, navViewport);
    const mainViewport = doc.createElement("div");
    mainViewport.className = "hilo-settings-viewport";
    this.scroller = doc.createElement("div");
    this.scroller.className = "hilo-settings-main";
    this.scroller.tabIndex = 0;
    this.main = doc.createElement("div");
    this.scroller.append(this.main);
    mainViewport.append(this.scroller);
    this.element.append(aside, mainViewport);
    this.scrollbars.push(
      attachThinScrollbar(navViewport, this.nav, "y"),
      attachThinScrollbar(mainViewport, this.scroller, "y"),
    );
    this.element.addEventListener("keydown", (event) => {
      if (event.isComposing || event.keyCode === 229) return;
      if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === "f") {
        event.preventDefault();
        event.stopPropagation();
        this.search.focus();
      }
      if (event.key === "Escape" && this.search.value) {
        event.preventDefault();
        event.stopPropagation();
        this.search.value = "";
        this.render();
      }
    });
    for (const section of SETTINGS_SECTIONS) {
      const row = doc.createElement("div");
      row.className = "hilo-settings-nav-row";
      row.append(
        this.button(section.label, () => this.select(section.id), "hilo-settings-nav-label"),
      );
      this.nav.append(row);
    }
    this.renderNavigation(false);
  }

  show(): void {
    if (this.element.hidden) {
      this.element.hidden = false;
      this.render();
    }
    this.search.focus();
  }
  /** What opening Settings shows: General, with nothing focused (no outline on arrival). */
  showGeneral(): void {
    this.showSection("general");
  }
  showSection(section: SettingsSectionId): void {
    this.element.hidden = false;
    this.select(section, false);
  }
  showCloud() {
    this.element.hidden = false;
    this.select("cloud", false);
  }
  showExternalAgents(): void {
    this.element.hidden = false;
    this.select("external-agents");
  }
  hide(): void {
    this.element.hidden = true;
  }
  destroy(): void {
    for (const scrollbar of this.scrollbars) scrollbar.destroy();
    this.panel?.destroy();
    this.panel = null;
    this.completionPanel?.destroy();
    this.completionPanel = null;
    this.appearancePanel?.destroy();
    this.appearancePanel = null;
    this.generalPanel?.destroy();
    this.generalPanel = null;
    this.agentsPanel?.destroy();
    this.agentsPanel = null;
    this.codePanel?.destroy();
    this.codePanel = null;
    this.terminalPanel?.destroy();
    this.terminalPanel = null;
    this.shortcutsPanel?.destroy();
    this.shortcutsPanel = null;
    this.cloudPanel?.destroy();
    this.sourcePanel?.destroy();
    this.sourcePanel = null;
    this.element.remove();
  }

  private button(label: string, action: () => void, className = ""): HTMLButtonElement {
    const button = this.doc.createElement("button");
    button.type = "button";
    button.textContent = label;
    button.className = className;
    button.addEventListener("click", action);
    return button;
  }

  private select(section: SettingsSectionId, focus = true): void {
    this.panel?.showCatalog();
    this.active = section;
    this.search.value = "";
    try {
      browserStorage(this.doc)?.setItem(SECTION_KEY, section);
    } catch {
      /* In-memory navigation still works. */
    }
    this.render();
    this.scroller.scrollTop = 0;
    if (focus) this.nav.querySelector<HTMLButtonElement>('[aria-current="page"]')?.focus();
  }

  private render(): void {
    // Build the local list off-screen. Only visiting the catalog requests network access.
    this.panel ??= new AgentRegistryPanel(
      this.doc,
      this.options.agentRegistry,
      undefined,
      () => {
        if (this.search.value) this.select("external-agents", false);
      },
      true,
    );
    const needle = this.search.value.trim().toLocaleLowerCase();
    this.renderNavigation(Boolean(needle));
    if (!needle && this.active !== "cloud") {
      this.cloudPanel?.destroy();
      this.cloudPanel = null;
    }
    // Keep matching sections mounted as the query narrows or expands.
    const previous = new Map(
      [...this.main.children].map((node) => [node.getAttribute("data-section"), node]),
    );
    let next = this.main.firstElementChild;
    this.scroller.setAttribute(
      "aria-label",
      needle
        ? "Search settings results"
        : `${SETTINGS_SECTIONS.find((s) => s.id === this.active)?.label} settings`,
    );
    let matches = 0;
    for (const section of SETTINGS_SECTIONS) {
      if (!needle && section.id !== this.active) continue;
      if (
        needle &&
        !`${section.label} ${section.groups.join(" ")} ${section.keywords}`
          .toLocaleLowerCase()
          .includes(needle)
      )
        continue;
      const existing = previous.get(section.id);
      if (existing && existing.hasAttribute("data-result") === Boolean(needle)) {
        while (next && next !== existing) {
          const stale = next;
          next = next.nextElementSibling;
          stale.remove();
        }
        next = existing.nextElementSibling;
        matches++;
        continue;
      }
      const content = this.doc.createElement("div");
      content.dataset.section = section.id;
      content.toggleAttribute("data-result", Boolean(needle));
      content.className = "hilo-settings-category is-wide";
      for (const groupName of section.groups) {
        const group = this.doc.createElement("section");
        group.className = "hilo-settings-group";
        group.dataset.group = groupName;
        if (section.id === "general") {
          this.generalPanel ??= new GeneralPanel(this.doc);
          group.append(this.generalPanel.element);
        } else if (section.id === "cloud") {
          this.cloudPanel ??= new CloudPanel(this.doc, this.options.cloudHost);
          group.append(this.cloudPanel.element);
        } else if (section.id === "source-control") {
          this.sourcePanel ??= new SourceControlPanel(this.doc);
          group.append(this.sourcePanel.element);
        } else if (section.id === "code") {
          this.codePanel ??= new CodePanel(this.doc);
          group.append(this.codePanel.element);
        } else if (section.id === "terminal") {
          this.terminalPanel ??= new TerminalPanel(this.doc);
          group.append(this.terminalPanel.element);
        } else if (section.id === "shortcuts") {
          this.shortcutsPanel ??= new ShortcutsPanel(this.doc);
          group.append(this.shortcutsPanel.element);
        } else if (section.id === "agents") {
          this.agentsPanel ??= new AgentsPanel(this.doc);
          group.append(this.agentsPanel.element);
          // AI Completion lives on the same page; only a host with local models offers it.
          const host = this.options.inlineCompletion;
          if (host) {
            this.completionPanel ??= new InlineCompletionPanel(this.doc, host);
            group.append(this.completionPanel.element);
          }
        } else if (section.id === "appearance") {
          const preferences = this.options.preferences;
          if (!preferences) continue;
          this.appearancePanel ??= new AppearancePanel(this.doc, preferences);
          group.append(this.appearancePanel.element);
        } else {
          this.panel.activate();
          group.append(this.panel.element);
        }
        content.append(group);
        matches++;
      }
      if (needle) {
        const title = this.doc.createElement("h3");
        title.className = "hilo-settings-result-title";
        title.textContent = section.label;
        content.prepend(title);
      }
      this.main.insertBefore(content, next);
    }
    while (next) {
      const stale = next;
      next = next.nextElementSibling;
      stale.remove();
    }
    if (!matches) {
      const empty = this.doc.createElement("div");
      empty.className = "hilo-settings-empty";
      empty.setAttribute("role", "status");
      const title = this.doc.createElement("h2");
      title.textContent = "No settings found";
      const hint = this.doc.createElement("p");
      hint.textContent = "Try a search such as agent, registry or install.";
      empty.append(
        title,
        hint,
        this.button("Clear search", () => {
          this.search.value = "";
          this.render();
          this.search.focus();
        }),
      );
      this.main.append(empty);
    }
    this.updateScrollbars();
  }

  private updateScrollbars(): void {
    for (const scrollbar of this.scrollbars) scrollbar.update();
  }

  private renderNavigation(searching: boolean): void {
    SETTINGS_SECTIONS.forEach((section, index) => {
      const row = this.nav.children[index];
      const label = row?.firstElementChild;
      if (!row || !label) return;
      if (!searching && this.active === section.id) {
        row.setAttribute("data-selected", "true");
        label.setAttribute("aria-current", "page");
      } else {
        row.removeAttribute("data-selected");
        label.removeAttribute("aria-current");
      }
    });
  }
}
