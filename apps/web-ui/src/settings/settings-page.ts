import type { PromptInput } from "@hilo/editor-cm6";
import { browserStorage } from "../state/ui-preferences.js";
import type { UiPreferences } from "../state/ui-preferences.js";
import { type ThinScrollbar, attachThinScrollbar } from "../ui/thin-scrollbar.js";
import { AgentRegistryPanel } from "./agent-registry-panel.js";
import type { AgentRegistryHost } from "./agent-registry.js";
import { AgentsPanel } from "./agents-panel.js";
import { AppearancePanel } from "./appearance-panel.js";
import { CodePanel } from "./code-panel.js";
import { textField } from "./controls.js";
import { GeneralPanel } from "./general-panel.js";
import { type InlineCompletionHost, InlineCompletionPanel } from "./inline-completion-panel.js";
import { SETTINGS_SECTIONS, type SettingsSectionId } from "./settings-content.js";
import { ShortcutsPanel } from "./shortcuts-panel.js";
import { SourceControlPanel } from "./source-control-panel.js";
import { TerminalPanel } from "./terminal-panel.js";

const SECTION_KEY = "hilo.settings.section.v1";

/** The Settings screen. Hiding it never removes or reparents the singleton code editor. */
export class SettingsPage {
  readonly element: HTMLElement;
  private readonly search: PromptInput;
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
  private sourcePanel: SourceControlPanel | null = null;

  constructor(
    private readonly doc: Document,
    private readonly options: {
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
    const field = textField(doc, {
      placeholder: "Search settings…",
      ariaLabel: "Search settings",
      search: true,
      className: "hilo-settings-search",
      onChange: () => this.render(),
    });
    const label = field.element;
    this.search = field.input;
    this.nav = doc.createElement("nav");
    this.nav.className = "hilo-settings-categories";
    this.nav.setAttribute("aria-label", "Settings sections");
    const navViewport = doc.createElement("div");
    navViewport.className = "hilo-settings-viewport hilo-settings-viewport--nav";
    navViewport.append(this.nav);
    aside.append(label, navViewport);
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
      if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === "f") {
        event.preventDefault();
        event.stopPropagation();
        this.search.focus();
      }
      if (event.key === "Escape" && this.search.getText()) {
        event.preventDefault();
        event.stopPropagation();
        this.search.setText("");
        this.render();
      }
    });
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
  showExternalAgents(): void {
    this.show();
    this.select("external-agents");
  }
  hide(): void {
    this.element.hidden = true;
  }
  destroy(): void {
    this.search.destroy();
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
    this.active = section;
    this.search.setText("");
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
    const needle = this.search.getText().trim().toLocaleLowerCase();
    this.renderNavigation(Boolean(needle));
    this.main.replaceChildren();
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
      const content = this.doc.createElement("div");
      content.className = "hilo-settings-category is-wide";
      for (const groupName of section.groups) {
        const group = this.doc.createElement("section");
        group.className = "hilo-settings-group";
        group.dataset.group = groupName;
        if (section.id === "general") {
          this.generalPanel ??= new GeneralPanel(this.doc);
          group.append(this.generalPanel.element);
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
          this.panel ??= new AgentRegistryPanel(this.doc, this.options.agentRegistry);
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
      this.main.append(content);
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
          this.search.setText("");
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
    const scrollTop = this.nav.scrollTop;
    this.nav.replaceChildren();
    for (const section of SETTINGS_SECTIONS) {
      const row = this.doc.createElement("div");
      row.className = "hilo-settings-nav-row";
      const label = this.button(
        section.label,
        () => this.select(section.id),
        "hilo-settings-nav-label",
      );
      if (!searching && this.active === section.id) {
        row.dataset.selected = "true";
        label.setAttribute("aria-current", "page");
      }
      row.append(label);
      this.nav.append(row);
    }
    this.nav.scrollTop = scrollTop;
    this.updateScrollbars();
  }
}
