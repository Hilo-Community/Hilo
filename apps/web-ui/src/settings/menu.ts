import { placeMenu } from "../sidebar/menu-placement.js";

/** Fit the popup inside the scrolling settings pane before moving keyboard focus. */
export function openSettingsMenu(trigger: HTMLButtonElement, menu: HTMLElement) {
  menu.hidden = false;
  trigger.setAttribute("aria-expanded", "true");
  menu.style.maxHeight = "";
  const bounds = trigger.closest(".hilo-settings-main")?.getBoundingClientRect();
  const anchor = trigger.parentElement?.getBoundingClientRect() ?? trigger.getBoundingClientRect();
  const { side, maxHeight } = placeMenu({
    anchor,
    height: menu.offsetHeight,
    gap: 6,
    bounds: bounds ?? { top: 0, bottom: trigger.ownerDocument.documentElement.clientHeight },
  });
  menu.dataset.placement = side;
  if (maxHeight !== undefined) menu.style.maxHeight = `${maxHeight}px`;
  menu.scrollTop = 0;
  const first =
    menu.querySelector<HTMLButtonElement>('button[aria-checked="true"]:not(:disabled)') ??
    menu.querySelector<HTMLButtonElement>("button:not(:disabled)");
  focusMenuItem(menu, first);
}

/** Reveal the keyboard selection by scrolling only the menu, never its ancestors. */
export function focusMenuItem(menu: HTMLElement, item?: HTMLElement | null) {
  if (!item) return;
  item.focus({ preventScroll: true });
  if (menu.scrollHeight <= menu.clientHeight) return;
  const box = menu.getBoundingClientRect();
  const rect = item.getBoundingClientRect();
  if (rect.top < box.top) menu.scrollTop -= box.top - rect.top;
  else if (rect.bottom > box.bottom) menu.scrollTop += rect.bottom - box.bottom;
}
