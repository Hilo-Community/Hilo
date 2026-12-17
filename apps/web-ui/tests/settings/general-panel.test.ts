// @vitest-environment happy-dom
import { afterEach, describe, expect, it } from "vitest";
import { GeneralPanel } from "../../src/settings/panels/general-panel.js";
import { readNotificationPreferences } from "../../src/stores/preferences/notification-preferences.js";
import { readStartupPreferences } from "../../src/stores/preferences/startup-preferences.js";

const items = (panel: GeneralPanel) => [
  ...menu(panel).querySelectorAll<HTMLButtonElement>('[role="menuitemradio"]'),
];
const trigger = (panel: GeneralPanel) =>
  panel.element.querySelector<HTMLButtonElement>(".hilo-general-trigger") as HTMLButtonElement;
const menu = (panel: GeneralPanel) =>
  panel.element.querySelector<HTMLElement>('[role="menu"]') as HTMLElement;

describe("GeneralPanel", () => {
  afterEach(() => localStorage.clear());

  it("lists the modes with a check on the current one, and saves a new choice", () => {
    const panel = new GeneralPanel(document);
    document.body.append(panel.element);
    expect(trigger(panel).textContent).toBe("Create");
    expect(menu(panel).hidden).toBe(true);

    trigger(panel).click();
    expect(menu(panel).hidden).toBe(false);
    expect(items(panel).map((i) => i.textContent)).toEqual([
      "Create",
      "Learn",
      "Develop",
      "Infrastructure",
      "Data",
    ]);
    expect(items(panel)[0]?.getAttribute("aria-checked")).toBe("true");
    expect(document.activeElement).toBe(items(panel)[0]);

    items(panel)[2]?.click();
    expect(menu(panel).hidden).toBe(true);
    expect(trigger(panel).textContent).toBe("Develop");
    expect(items(panel)[2]?.getAttribute("aria-checked")).toBe("true");
    expect(items(panel)[2]?.querySelector("svg")).not.toBeNull();
    expect(items(panel)[0]?.querySelector("svg")).toBeNull();
    panel.destroy();

    const again = new GeneralPanel(document);
    expect(trigger(again).textContent).toBe("Develop");
    again.destroy();
  });

  it("closes on Escape and on a click outside", () => {
    const panel = new GeneralPanel(document);
    document.body.append(panel.element);
    trigger(panel).click();
    menu(panel).dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    expect(menu(panel).hidden).toBe(true);
    expect(document.activeElement).toBe(trigger(panel));

    trigger(panel).click();
    document.body.dispatchEvent(new Event("pointerdown", { bubbles: true }));
    expect(menu(panel).hidden).toBe(true);
    panel.destroy();
  });

  it("saves the Startup switches and window restoration", () => {
    const panel = new GeneralPanel(document);
    document.body.append(panel.element);
    const switches = [...panel.element.querySelectorAll<HTMLButtonElement>('[role="switch"]')];
    const [tips, resume] = switches;
    const sound = switches[5];
    sound?.click();
    expect(readNotificationPreferences(document).completionSound).toBe(false);
    expect(tips?.getAttribute("aria-checked")).toBe("true");
    tips?.click();
    resume?.click();
    panel.element
      .querySelectorAll<HTMLButtonElement>(
        '[aria-label="Window Restoration"] [role="menuitemradio"]',
      )[1]
      ?.click();
    expect(readStartupPreferences(document)).toEqual({
      tips: false,
      windowRestoration: "Agent Window",
      continueAgents: false,
    });
    panel.destroy();
  });
});
