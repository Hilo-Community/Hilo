import type { CloudHost } from "@hilo/web-ui";
import { invoke } from "@tauri-apps/api/core";
export const cloudHost: CloudHost = {
  session: (action, server, token) => invoke("cloud_session_command", { action, server, token }),
  deploy: (target, distRoot, targetDigest) =>
    targetDigest
      ? invoke("rollback_build_command", { target, targetDigest })
      : invoke("publish_build_command", { target, distRoot }),
  open: (url) => invoke("agent_open_link_command", { url }),
  settings: () => invoke("open_settings_window_command", { section: "cloud" }),
};
