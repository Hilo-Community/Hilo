import {
  type NotificationPreferences,
  readNotificationPreferences,
  saveNotificationPreferences,
} from "../../stores/preferences/notification-preferences.js";
import {
  RESTORE_OPTIONS,
  type StartupPreferences,
  readStartupPreferences,
  saveStartupPreferences,
} from "../../stores/preferences/startup-preferences.js";
import { WORK_MODES, type WorkMode, readWorkMode, saveWorkMode } from "../../stores/work-mode.js";
import { Picker, card, row, toggle } from "../controls.js";

export { WORK_MODES, type WorkMode } from "../../stores/work-mode.js";

/** General settings: the work mode, what happens at startup and how Hilo gets your attention. */
export class GeneralPanel {
  readonly element: HTMLElement;
  private readonly pickers: ReadonlyArray<{ close(): void }>;
  private startup: StartupPreferences;
  private notifications: NotificationPreferences;

  constructor(private readonly doc: Document) {
    const mode: WorkMode = readWorkMode(doc) ?? WORK_MODES[0];
    this.startup = readStartupPreferences(doc);
    this.notifications = readNotificationPreferences(doc);
    this.element = doc.createElement("section");
    this.element.className = "hilo-general";
    this.element.setAttribute("aria-label", "General");

    const title = doc.createElement("h2");
    title.textContent = "General";
    const heading = doc.createElement("h3");
    heading.textContent = "Startup";

    const modePicker = new Picker<WorkMode>(doc, {
      label: "Mode",
      labelId: "hilo-general-mode-label",
      values: WORK_MODES,
      current: mode,
      onChoose: (value) => saveWorkMode(doc, value),
    });
    const restorePicker = new Picker(doc, {
      label: "Window Restoration",
      labelId: "hilo-general-restore-label",
      values: RESTORE_OPTIONS,
      checkAtEnd: true,
      current: this.startup.windowRestoration,
      onChoose: (windowRestoration) => this.save({ windowRestoration }),
    });
    this.pickers = [modePicker, restorePicker];

    const modeCard = card(
      doc,
      row(doc, "mode", "Mode", "What you mainly use Hilo for.", modePicker.element),
    );
    const startupCard = card(
      doc,
      row(
        doc,
        "tips",
        "Tips",
        "Show rotating tips on the empty screen",
        toggle(doc, this.startup.tips, "hilo-general-tips-label", (tips) => this.save({ tips })),
      ),
      row(
        doc,
        "restore",
        "Window Restoration",
        "Controls which windows Hilo restores on startup",
        restorePicker.element,
      ),
      row(
        doc,
        "continue",
        "Continue Interrupted Agents",
        "Automatically resume working on agents and their subagents after a reload or restart",
        toggle(doc, this.startup.continueAgents, "hilo-general-continue-label", (continueAgents) =>
          this.save({ continueAgents }),
        ),
      ),
    );
    const notificationsHeading = doc.createElement("h3");
    notificationsHeading.textContent = "Notifications";
    const notificationsCard = card(
      doc,
      this.notificationRow(
        "system",
        "systemNotifications",
        "System Notifications",
        "Show a system notification when an agent you are not watching finishes",
      ),
      this.notificationRow(
        "warning",
        "warningNotifications",
        "Warning Notifications",
        "Show notifications for less urgent issues",
      ),
      this.notificationRow("menubar", "menuBarIcon", "Menu Bar Icon", "Show Hilo in menu bar"),
      this.notificationRow(
        "sound",
        "completionSound",
        "Completion Sound",
        "Play a sound when agents finish",
      ),
    );
    // Facts, not switches (crates/model-gateway/README.md): nothing here can be turned off.
    const privacyHeading = doc.createElement("h3");
    privacyHeading.textContent = "Privacy";
    const privacyCard = card(
      doc,
      row(
        doc,
        "completion-privacy",
        "AI Completion",
        "Inline completion only uses models running on this computer.",
      ),
      row(doc, "keys-privacy", "API Keys", "Agent keys stay in your system keyring."),
      row(
        doc,
        "agents-privacy",
        "External Agents",
        "Agents you connect may send your code to their provider.",
      ),
    );
    this.element.append(
      title,
      modeCard,
      heading,
      startupCard,
      notificationsHeading,
      notificationsCard,
      privacyHeading,
      privacyCard,
    );
  }

  destroy(): void {
    for (const picker of this.pickers) picker.close();
    this.element.remove();
  }

  private save(change: Partial<StartupPreferences>): void {
    this.startup = { ...this.startup, ...change };
    saveStartupPreferences(this.doc, this.startup);
  }

  private notificationRow(
    id: string,
    key: keyof NotificationPreferences,
    name: string,
    about: string,
  ): HTMLElement {
    const control = toggle(
      this.doc,
      this.notifications[key],
      `hilo-general-${id}-label`,
      (value) => {
        this.notifications = { ...this.notifications, [key]: value };
        saveNotificationPreferences(this.doc, this.notifications);
      },
    );
    return row(this.doc, id, name, about, control);
  }
}
