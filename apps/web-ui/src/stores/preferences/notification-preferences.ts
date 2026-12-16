import { browserStorage } from "./ui-preferences.js";

export interface NotificationPreferences {
  readonly systemNotifications: boolean;
  readonly warningNotifications: boolean;
  readonly menuBarIcon: boolean;
  readonly completionSound: boolean;
}

export const NOTIFICATIONS_KEY = "hilo.settings.notifications.v1";
/** The two alerts Hilo already gives are on; the two it cannot give yet are off. */
const DEFAULTS: NotificationPreferences = {
  systemNotifications: true,
  warningNotifications: false,
  menuBarIcon: false,
  completionSound: true,
};

/** Read fresh each time: the Settings window writes it from another document. */
export function readNotificationPreferences(doc: Document): NotificationPreferences {
  try {
    const data = JSON.parse(browserStorage(doc)?.getItem(NOTIFICATIONS_KEY) ?? "null");
    return {
      systemNotifications: data?.systemNotifications !== false,
      warningNotifications: data?.warningNotifications === true,
      menuBarIcon: data?.menuBarIcon === true,
      completionSound: data?.completionSound !== false,
    };
  } catch {
    return DEFAULTS;
  }
}

export function saveNotificationPreferences(doc: Document, next: NotificationPreferences): void {
  try {
    browserStorage(doc)?.setItem(NOTIFICATIONS_KEY, JSON.stringify(next));
  } catch {
    /* The choice still applies while Settings stays open. */
  }
}
