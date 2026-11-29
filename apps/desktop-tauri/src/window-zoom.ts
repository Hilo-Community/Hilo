import { readUiZoom } from "@hilo/web-ui";
import { getCurrentWebview } from "@tauri-apps/api/webview";

/** Gives this window the zoom chosen in Settings, now and whenever the Settings window changes it. */
export function watchWindowZoom(): void {
  let applied = 1;
  const apply = () => {
    const zoom = readUiZoom(document);
    if (zoom === applied) return;
    applied = zoom;
    void getCurrentWebview()
      .setZoom(zoom)
      .catch((error: unknown) => console.warn("[hilo] zoom could not be applied", error));
  };
  apply();
  window.addEventListener("storage", apply);
}
