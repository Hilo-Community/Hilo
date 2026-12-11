interface TabAction {
  readonly label: string;
  readonly icon: string;
  readonly run: (() => void) | undefined;
}

/** The quick actions shown when a new inspector tab is selected. */
export class NewInspectorTab {
  readonly element: HTMLElement;
  private readonly buttons: HTMLButtonElement[];

  constructor(doc: Document, actions: readonly TabAction[]) {
    this.element = doc.createElement("div");
    this.element.className = "hilo-inspector-launcher";
    this.element.hidden = true;

    const list = doc.createElement("div");
    list.className = "hilo-inspector-launcher-options";
    this.buttons = actions.map(({ label, icon, run }, index) => {
      const button = doc.createElement("button");
      button.type = "button";
      button.innerHTML = icon;
      button.append(label);
      button.disabled = !run;
      if (run) {
        const shortcut = String(index + 1);
        const key = doc.createElement("kbd");
        key.textContent = shortcut;
        key.setAttribute("aria-hidden", "true");
        button.setAttribute("aria-keyshortcuts", shortcut);
        button.append(key);
        button.addEventListener("click", run);
      }
      list.append(button);
      return button;
    });
    this.element.append(list);

    list.addEventListener("keydown", (event) => {
      if (event.isComposing || event.altKey || event.ctrlKey || event.metaKey) return;
      const shortcut = this.buttons.find(
        (button) => button.getAttribute("aria-keyshortcuts") === event.key,
      );
      if (shortcut) {
        event.preventDefault();
        shortcut.click();
        return;
      }
      if (event.key !== "ArrowDown" && event.key !== "ArrowUp") return;
      const available = this.buttons.filter((button) => !button.disabled);
      const index = available.findIndex((button) => button === doc.activeElement);
      if (index < 0) return;
      event.preventDefault();
      const direction = event.key === "ArrowDown" ? 1 : -1;
      available[(index + direction + available.length) % available.length]?.focus();
    });
  }

  focus(): void {
    this.buttons.find((button) => !button.disabled)?.focus();
  }
}
