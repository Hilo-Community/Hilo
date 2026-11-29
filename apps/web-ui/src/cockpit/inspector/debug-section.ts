const CHEVRON =
  '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m6 9 6 6 6-6"/></svg>';

export interface DebugSectionAction {
  readonly label: string;
  readonly icon: string;
  readonly run: () => void;
}

/**
 * A collapsible section of the Debug sidebar (a `<details>`): an uppercase title with a chevron,
 * optional icon actions on the right of the header, then `body`.
 */
export function createDebugSection(
  doc: Document,
  title: string,
  body: HTMLElement,
  actions: readonly DebugSectionAction[] = [],
): HTMLDetailsElement {
  const section = doc.createElement("details");
  section.className = "hilo-debug-section";
  section.open = true;
  const summary = doc.createElement("summary");
  const chevron = doc.createElement("span");
  chevron.className = "hilo-debug-section-chevron";
  chevron.innerHTML = CHEVRON;
  const heading = doc.createElement("h4");
  heading.textContent = title;
  summary.append(chevron, heading);
  if (actions.length > 0) {
    const bar = doc.createElement("span");
    bar.className = "hilo-debug-section-actions";
    for (const action of actions) {
      const button = doc.createElement("button");
      button.type = "button";
      button.className = "hilo-debug-icon-button";
      button.setAttribute("aria-label", action.label);
      button.title = action.label;
      button.innerHTML = action.icon;
      button.addEventListener("click", (event) => {
        // A header action must not fold the section.
        event.preventDefault();
        section.open = true;
        action.run();
      });
      bar.append(button);
    }
    summary.append(bar);
  }
  body.classList.add("hilo-debug-section-body");
  section.append(summary, body);
  return section;
}
