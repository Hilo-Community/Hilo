import { type PromptInput, createPromptInput } from "@hilo/editor-cm6";
/** The controls shared by the Settings pages: cards of rows, switches and menu pickers. */
const CHECK =
  '<svg aria-hidden="true" width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.5" stroke-linecap="round" stroke-linejoin="round"><path d="m4 12 5 5L20 6"/></svg>';
const CHEVRON_DOWN =
  '<svg aria-hidden="true" width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><path d="m6 9 6 6 6-6"/></svg>';

/** A button that opens a menu marking the current choice with a check. */
export class Picker<T extends string> {
  readonly element: HTMLElement;
  private readonly trigger: HTMLButtonElement;
  private readonly value: HTMLElement;
  private readonly menu: HTMLElement;
  private readonly onOutside = (event: Event) => {
    if (!this.element.contains(event.target as Node)) this.close();
  };

  constructor(
    private readonly doc: Document,
    private readonly options: {
      label: string;
      labelId: string;
      values: readonly T[];
      current: T;
      onChoose: (value: T) => void;
      /** Puts the check after the name instead of before it. */
      checkAtEnd?: boolean;
      /** A second, muted line under a choice. */
      descriptions?: Partial<Record<T, string>>;
      /** Choices shown but not selectable. */
      disabled?: readonly T[];
    },
  ) {
    this.element = doc.createElement("div");
    this.element.className = "hilo-general-picker";
    this.trigger = doc.createElement("button");
    this.trigger.type = "button";
    this.trigger.className = "hilo-general-trigger";
    this.trigger.setAttribute("aria-haspopup", "menu");
    this.trigger.setAttribute("aria-expanded", "false");
    this.trigger.setAttribute("aria-labelledby", options.labelId);
    this.value = doc.createElement("span");
    const arrow = doc.createElement("span");
    arrow.className = "hilo-general-arrows";
    arrow.innerHTML = CHEVRON_DOWN;
    this.trigger.append(this.value, arrow);
    this.trigger.addEventListener("click", () => (this.menu.hidden ? this.open() : this.close()));
    this.trigger.addEventListener("keydown", (event) => {
      if (event.key === "ArrowDown" || event.key === "ArrowUp") {
        event.preventDefault();
        this.open();
      }
    });

    this.menu = doc.createElement("div");
    this.menu.className = "hilo-glass-menu";
    this.menu.classList.toggle("is-check-end", options.checkAtEnd === true);
    this.menu.setAttribute("role", "menu");
    this.menu.setAttribute("aria-label", options.label);
    this.menu.hidden = true;
    this.menu.addEventListener("keydown", (event) => this.onMenuKey(event));
    this.element.append(this.trigger, this.menu);
    this.render(options.current);
  }

  setValue(value: T): void {
    this.render(value);
  }

  close(focusTrigger = false): void {
    if (this.menu.hidden) return;
    this.menu.hidden = true;
    this.trigger.setAttribute("aria-expanded", "false");
    this.doc.removeEventListener("pointerdown", this.onOutside, true);
    if (focusTrigger) this.trigger.focus();
  }

  private items(): HTMLButtonElement[] {
    return [
      ...this.menu.querySelectorAll<HTMLButtonElement>('[role="menuitemradio"]:not(:disabled)'),
    ];
  }

  private open(): void {
    this.menu.hidden = false;
    this.trigger.setAttribute("aria-expanded", "true");
    this.doc.addEventListener("pointerdown", this.onOutside, true);
    (
      this.items().find((i) => i.getAttribute("aria-checked") === "true") ?? this.items()[0]
    )?.focus();
  }

  private onMenuKey(event: KeyboardEvent): void {
    const items = this.items();
    const at = items.indexOf(this.doc.activeElement as HTMLButtonElement);
    if (event.key === "Escape" || event.key === "Tab") {
      event.preventDefault();
      event.stopPropagation();
      this.close(true);
    } else if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      event.preventDefault();
      const step = event.key === "ArrowDown" ? 1 : -1;
      items[(at + step + items.length) % items.length]?.focus();
    } else if (event.key === "Home" || event.key === "End") {
      event.preventDefault();
      items[event.key === "Home" ? 0 : items.length - 1]?.focus();
    }
  }

  private render(current: T): void {
    this.value.textContent = current;
    this.menu.replaceChildren();
    for (const value of this.options.values) {
      const item = this.doc.createElement("button");
      item.type = "button";
      item.setAttribute("role", "menuitemradio");
      item.setAttribute("aria-checked", String(value === current));
      item.tabIndex = -1;
      const check = this.doc.createElement("span");
      check.className = "hilo-glass-menu-check";
      if (value === current) check.innerHTML = CHECK;
      const name = this.doc.createElement("span");
      name.textContent = value;
      const description = this.options.descriptions?.[value];
      if (description) {
        const detail = this.doc.createElement("small");
        detail.textContent = description;
        name.append(detail);
      }
      item.disabled = this.options.disabled?.includes(value) === true;
      item.append(check, name);
      item.addEventListener("click", () => {
        this.options.onChoose(value);
        this.render(value);
        this.close(true);
      });
      this.menu.append(item);
    }
  }
}

export function card(doc: Document, ...rows: HTMLElement[]): HTMLElement {
  const element = doc.createElement("div");
  element.className = "hilo-general-card";
  element.append(...rows);
  return element;
}

export function row(
  doc: Document,
  id: string,
  name: string,
  about: string,
  control?: HTMLElement,
): HTMLElement {
  const element = doc.createElement("div");
  element.className = "hilo-general-row";
  const text = doc.createElement("div");
  const label = doc.createElement("span");
  label.className = "hilo-general-label";
  label.id = `hilo-general-${id}-label`;
  label.textContent = name;
  const description = doc.createElement("p");
  description.textContent = about;
  text.append(label, description);
  element.append(text);
  if (control) element.append(control);
  return element;
}

export function toggle(
  doc: Document,
  initial: boolean,
  labelId: string,
  onChange: (checked: boolean) => void,
): HTMLButtonElement {
  const button = doc.createElement("button");
  button.type = "button";
  button.className = "hilo-switch";
  button.setAttribute("role", "switch");
  button.setAttribute("aria-labelledby", labelId);
  button.setAttribute("aria-checked", String(initial));
  button.addEventListener("click", () => {
    const checked = button.getAttribute("aria-checked") !== "true";
    button.setAttribute("aria-checked", String(checked));
    onChange(checked);
  });
  return button;
}

export function stepper(
  doc: Document,
  name: string,
  range: { min: number; max: number; step: number },
  initial: number,
  unit: string,
  onChange: (value: number) => void,
): HTMLElement {
  const element = doc.createElement("div");
  element.className = "hilo-stepper";
  element.setAttribute("role", "group");
  element.setAttribute("aria-label", name);
  const output = doc.createElement("output");
  let value = initial;
  const button = (text: string, label: string, delta: number) => {
    const control = doc.createElement("button");
    control.type = "button";
    control.textContent = text;
    control.setAttribute("aria-label", `${label} ${name}`);
    control.addEventListener("click", () => {
      value = Math.max(range.min, Math.min(range.max, value + delta));
      show();
      onChange(value);
    });
    return control;
  };
  const less = button("−", "Decrease", -range.step);
  const more = button("+", "Increase", range.step);
  const show = () => {
    output.textContent = `${value}${unit}`;
    less.disabled = value <= range.min;
    more.disabled = value >= range.max;
  };
  show();
  element.append(less, output, more);
  return element;
}

const SEARCH_GLYPH =
  '<svg aria-hidden="true" width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><circle cx="10.5" cy="10.5" r="8.5"/><path d="m17 17 5 5"/></svg>';

/**
 * A one-line text field drawn by CodeMirror, like the app's other fields (the sidebar and
 * workspace searches): its own caret and selection, in a bordered pill.
 */
export function textField(
  doc: Document,
  options: {
    placeholder: string;
    ariaLabel: string;
    value?: string;
    search?: boolean;
    className?: string;
    onChange: (text: string) => void;
  },
): { element: HTMLElement; input: PromptInput } {
  const element = doc.createElement("div");
  element.className = `hilo-field${options.className ? ` ${options.className}` : ""}`;
  if (options.search) element.insertAdjacentHTML("afterbegin", SEARCH_GLYPH);
  const input = createPromptInput(element, {
    placeholder: options.placeholder,
    ariaLabel: options.ariaLabel,
    maxLength: 2000,
    maxHeight: 24,
    onSubmit: () => {},
    onChange: (text) => options.onChange(text.replace(/\n/g, " ")),
  });
  if (options.value) input.setText(options.value);
  return { element, input };
}
