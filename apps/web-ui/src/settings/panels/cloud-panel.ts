import { CHEVRON_ICON } from "../../sidebar/icons.js";
import { browserStorage } from "../../stores/preferences/ui-preferences.js";
import { PUBLISH_ICON } from "../../theme/icons.js";
import { textInput } from "../../ui/text-input.js";
import { card, row } from "../controls.js";
import { PanelNotices } from "../notice.js";

interface Deployment {
  digest: string;
  active: boolean;
  created_ms: number;
}
interface Session {
  server: string;
  workspace: string | null;
  account: { tenant: string; project: string | null; deployments: Deployment[] } | null;
  error: string | null;
}
interface Target {
  workspace: string;
  server: string;
  tenant: string;
  project: string;
}
export interface CloudHost {
  session(
    action: "status" | "login" | "connect" | "disconnect",
    server?: string,
    token?: string,
  ): Promise<Session>;
  deploy(target: Target, folder: string, digest?: string): Promise<{ pointer_url: string }>;
  open(url: string): Promise<void>;
  settings(): Promise<void>;
}
function action(doc: Document, label: string, click: () => void) {
  const button = doc.createElement("button");
  button.type = "button";
  button.className = "hilo-general-trigger hilo-cloud-action";
  button.textContent = label;
  button.onclick = click;
  return button;
}
function input(doc: Document, name: string, value: string, placeholder: string) {
  const el = textInput(doc);
  el.classList.add("hilo-field", "hilo-field--inline");
  el.value = value;
  el.placeholder = placeholder;
  el.setAttribute("aria-label", name);
  el.autocomplete = "off";
  return el;
}
function title(doc: Document, name: string, level: "h2" | "h3" = "h3") {
  const el = doc.createElement(level);
  el.textContent = name;
  return el;
}
const serverKey = "hilo.cloud.server.v1";
const folderKey = (path: string) => `hilo.cloud.folder.v1:${path}`;
function saved(doc: Document, key: string, fallback = "") {
  try {
    return browserStorage(doc)?.getItem(key) || fallback;
  } catch {
    return fallback;
  }
}
function save(doc: Document, key: string, value: string) {
  const store = browserStorage(doc);
  if (!store) throw new Error("Settings storage is unavailable.");
  store.setItem(key, value);
}
function message(error: unknown) {
  return error instanceof Error ? error.message : String(error);
}
function status(doc: Document) {
  const el = doc.createElement("p");
  el.className = "hilo-cloud-status";
  el.setAttribute("role", "status");
  return el;
}
export class CloudPanel {
  readonly element: HTMLElement;
  private readonly notices = new PanelNotices();
  private generation = 0;
  private progress: ReturnType<typeof setTimeout> | undefined;
  constructor(
    private doc: Document,
    private host?: CloudHost,
  ) {
    this.element = doc.createElement("section");
    this.element.className = "hilo-general hilo-cloud";
    this.element.setAttribute("aria-label", "Cloud");
    this.refresh();
  }
  destroy() {
    this.notices.clear();
    clearTimeout(this.progress);
    this.generation++;
    this.element.remove();
  }
  refresh() {
    const id = ++this.generation;
    clearTimeout(this.progress);
    if (!this.element.firstChild) {
      this.element.append(
        title(this.doc, "Cloud", "h2"),
        title(this.doc, this.host ? "Account" : "Cloud is available in the desktop app."),
      );
    }
    if (!this.host) return;
    this.element.setAttribute("aria-busy", "true");
    this.progress = setTimeout(() => {
      if (this.element.querySelector(".hilo-general-card")) return;
      const note = status(this.doc);
      note.textContent = "Checking connection…";
      this.element.append(note);
    }, 180);
    void this.host
      .session("status")
      .then((s) => {
        if (id === this.generation) this.render(s);
      })
      .catch((e) => {
        if (id === this.generation)
          this.render({ server: "", account: null, workspace: null, error: message(e) });
      });
  }
  private render(s: Session) {
    this.notices.clear();
    clearTimeout(this.progress);
    this.element.removeAttribute("aria-busy");
    const { doc, element, host } = this;
    if (!host) return;
    const note = status(doc);
    this.notices.show(note, s.error);
    const server = input(
      doc,
      "Server URL",
      s.server || saved(doc, serverKey),
      "https://cloud.example.com",
    );
    const token = input(doc, "Session token", "", "Paste session token");
    server.oninput = token.oninput = () => this.notices.show(note, "");
    token.type = "password";
    const advanced = doc.createElement("details");
    advanced.open = !server.value;
    const summary = doc.createElement("summary");
    const arrow = doc.createElement("span");
    arrow.className = "sidebar-chevron";
    arrow.innerHTML = CHEVRON_ICON;
    summary.append(arrow, "Advanced");
    server.disabled = !!s.account;
    advanced.append(
      summary,
      row(doc, "cloud-server", "Server URL", "Use HTTPS or a local test server.", server),
    );
    const run = async (kind: "login" | "connect" | "disconnect") => {
      const url = server.value.trim();
      if (kind !== "disconnect" && !url) {
        this.notices.show(note, "Enter your cloud server URL in Advanced.");
        advanced.open = true;
        server.focus();
        return;
      }
      const value = token.value.trim();
      if (kind === "connect") token.value = "";
      if (kind === "connect" && !value) {
        this.notices.show(note, "Paste the session token from your browser.");
        token.focus();
        return;
      }
      const id = ++this.generation;
      this.notices.show(note, "");
      element.inert = true;
      this.progress = setTimeout(() => {
        this.notices.show(note, kind === "disconnect" ? "Disconnecting…" : "Connecting…", true);
      }, 180);
      try {
        const result = await host.session(kind, url, kind === "connect" ? value : undefined);
        if (id !== this.generation) return;
        if (kind === "login") {
          this.notices.show(
            note,
            "Finish signing in in your browser, then paste the bearer_token in Session token.",
          );
          element.inert = false;
          token.focus();
        } else {
          this.render(result);
        }
        if (kind !== "disconnect") save(doc, serverKey, result.server);
      } catch (e) {
        if (id === this.generation) this.notices.show(note, message(e));
      } finally {
        if (id === this.generation) clearTimeout(this.progress);
        element.inert = false;
      }
    };
    const account = card(
      doc,
      row(
        doc,
        "cloud-session",
        s.account ? "Connected" : "Not connected",
        s.account ? s.server : server.value || "Enter your server URL in Advanced, then sign in.",
        action(
          doc,
          s.account ? "Disconnect" : "Sign in",
          () => void run(s.account ? "disconnect" : "login"),
        ),
      ),
    );
    if (!s.account) {
      const controls = doc.createElement("div");
      controls.className = "hilo-cloud-controls";
      controls.append(
        token,
        action(doc, "Connect", () => void run("connect")),
      );
      token.onkeydown = (e) => {
        if (e.key === "Enter") void run("connect");
      };
      account.append(
        row(
          doc,
          "cloud-token",
          "Session token",
          "Kept in memory until you disconnect or quit.",
          controls,
        ),
      );
    }
    account.append(advanced);
    const workspace = s.workspace;
    const folder = input(
      doc,
      "Output folder",
      workspace ? saved(doc, folderKey(workspace), "dist") : "",
      "dist",
    );
    folder.disabled = !workspace;
    const folderNote = status(doc);
    folder.oninput = () => this.notices.show(folderNote, "");
    folder.onchange = () => {
      if (!workspace) return;
      const value = folder.value.trim();
      if (value.split(/[\\/]/).some((p) => !p || p === "." || p === "..") || value.includes("\\")) {
        this.notices.show(folderNote, "Use a relative folder such as dist or build.");
        folder.value = saved(doc, folderKey(workspace), "dist");
        return;
      }
      try {
        save(doc, folderKey(workspace), value);
        folder.value = value;
        this.notices.show(folderNote, "Saved for this workspace.");
      } catch (e) {
        this.notices.show(folderNote, message(e));
      }
    };
    folder.onkeydown = (e) => {
      if (e.key === "Enter") folder.blur();
    };
    const project = s.account?.project;
    element.replaceChildren(
      title(doc, "Cloud", "h2"),
      title(doc, "Account"),
      account,
      note,
      title(doc, "Deployment"),
      card(
        doc,
        row(
          doc,
          "cloud-project",
          "Pages project",
          project || "Assigned by your cloud server when you connect.",
        ),
        row(
          doc,
          "cloud-domain",
          "Domain",
          project ? `${project}.pages.dev` : "Available after connection.",
        ),
        row(
          doc,
          "cloud-folder",
          "Output folder",
          workspace ? `Relative to ${workspace}` : "Open a workspace to choose a build folder.",
          folder,
        ),
      ),
      folderNote,
      title(doc, "Security"),
      card(
        doc,
        row(
          doc,
          "cloud-judge",
          "Judge validation",
          "Publishing requires an accepted green review for the saved files.",
          title(doc, "Required"),
        ),
        row(
          doc,
          "cloud-confirm",
          "Deployment confirmation",
          "Review the destination before publishing or restoring a deployment.",
          title(doc, "Required"),
        ),
      ),
    );
  }
}

export function installPublish(doc: Document, rail: HTMLElement, host: CloudHost) {
  const button = doc.createElement("button");
  button.type = "button";
  button.className = "hilo-activity-btn flex items-center justify-center";
  button.title = "Publish";
  button.setAttribute("aria-label", "Publish");
  button.setAttribute("aria-haspopup", "dialog");
  button.innerHTML = PUBLISH_ICON;
  rail.insertBefore(button, rail.querySelector(".hilo-settings-btn"));
  const dialog = doc.createElement("dialog");
  dialog.className = "hilo-cloud-dialog";
  dialog.setAttribute("aria-label", "Publish");
  doc.body.append(dialog);
  const body = doc.createElement("div");
  body.className = "hilo-general hilo-cloud";
  let busy = false;
  const footer = doc.createElement("footer");
  footer.className = "hilo-cloud-controls";
  const cancel = action(doc, "Cancel", () => dialog.close());
  const note = status(doc);
  const content = doc.createElement("div");
  content.className = "hilo-cloud-content";
  body.append(title(doc, "Publish", "h2"), note, content, footer);
  dialog.append(body);
  let current = 0;

  const settings = action(doc, "Cloud settings", () => {
    void host
      .settings()
      .then(() => dialog.close())
      .catch((e) => {
        note.textContent = message(e);
      });
  });
  footer.append(settings, cancel);
  const load = async (link?: string) => {
    const id = ++current;
    content.replaceChildren();
    note.textContent = "Checking connection…";
    try {
      const { account, workspace, server, error } = await host.session("status");
      if (current !== id) return;
      if (!account?.project || !workspace) {
        note.textContent =
          error ||
          (!account
            ? "Connect your account in Settings → Cloud."
            : !workspace
              ? "Open a workspace to publish."
              : "No Pages project assigned.");
        return;
      }
      const target = { project: account.project, tenant: account.tenant, workspace, server };
      const folder = saved(doc, folderKey(workspace), "dist");
      const deploy = async (digest?: string) => {
        if (busy) return;
        busy = true;
        content.inert = true;
        footer.inert = true;
        note.textContent = digest ? "Restoring…" : "Preparing build…";
        try {
          const result = await host.deploy(target, folder, digest);
          if (id === current) await load(result.pointer_url);
        } catch (e) {
          if (id === current) note.textContent = message(e);
        } finally {
          busy = false;
          content.inert = false;
          footer.inert = false;
        }
      };
      note.textContent = "";
      if (link)
        note.append(
          "Deployment complete. ",
          action(
            doc,
            "Open site",
            () =>
              void host.open(link).catch((e) => {
                note.textContent = message(e);
              }),
          ),
        );
      content.append(
        card(
          doc,
          row(
            doc,
            "publish-folder",
            workspace.split(/[\\/]/).pop() || workspace,
            `${folder} → ${target.project}.pages.dev`,
            action(doc, "Publish", () => void deploy()),
          ),
        ),
        title(doc, "Deployment history"),
      );
      if (account.deployments.length)
        content.append(
          card(
            doc,
            ...account.deployments.map((d) =>
              row(
                doc,
                `deployment-${d.digest}`,
                d.digest.slice(0, 12),
                new Date(d.created_ms).toLocaleString(),
                d.active ? title(doc, "Live") : action(doc, "Restore", () => void deploy(d.digest)),
              ),
            ),
          ),
        );
      else content.append(title(doc, "No deployments yet."));
    } catch (e) {
      if (id === current) {
        note.textContent = message(e);
      }
    }
  };
  dialog.oncancel = (event) => {
    if (busy) event.preventDefault();
  };
  dialog.onclose = () => {
    current++;
  };
  button.onclick = () => {
    dialog.showModal();
    // showModal focuses the first control or the dialog itself.
    const focused = doc.activeElement;
    if (focused instanceof HTMLElement && dialog.contains(focused)) focused.blur();
    void load();
  };
  return () => {
    current++;
    dialog.remove();
    button.remove();
  };
}
