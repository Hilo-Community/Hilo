// @vitest-environment happy-dom
import { afterEach, expect, it, vi } from "vitest";
import {
  type CloudHost,
  CloudPanel,
  installPublish,
} from "../../src/settings/panels/cloud-panel.js";

const account = {
  tenant: "demo",
  project: "test-site",
  deployments: [
    { digest: "a".repeat(64), active: true, created_ms: 5000 },
    { digest: "b".repeat(64), active: false, created_ms: 2500 },
  ],
};
const server = "https://cloud.example.org/";
function fixture(initial: boolean) {
  let connected = initial;
  const host: CloudHost = {
    session: vi.fn(async (action) => {
      if (action === "connect") connected = true;
      if (action === "disconnect") connected = false;
      return { server, workspace: "/project", account: connected ? account : null, error: null };
    }),
    deploy: vi.fn(async () => ({ pointer_url: "https://test-site.pages.dev/" })),
    settings: vi.fn(async () => {}),
    open: vi.fn(async () => {}),
  };
  return host;
}
const button = (text: string) => {
  const el = Array.from(document.querySelectorAll("button")).find((b) => b.textContent === text);
  if (!el) throw Error(text);
  return el;
};
afterEach(() => {
  document.body.replaceChildren();
  localStorage.clear();
});
it("keeps the account visible during refresh and skips brief connection notices", async () => {
  const panel = new CloudPanel(document, fixture(true));
  document.body.append(panel.element);
  expect(panel.element.textContent).not.toContain("Checking connection");
  await vi.waitFor(() => expect(button("Disconnect")).toBeDefined());
  const current = button("Disconnect");
  panel.refresh();
  expect(button("Disconnect")).toBe(current);
  await vi.waitFor(() => expect(panel.element.hasAttribute("aria-busy")).toBe(false));
  panel.destroy();
});

it("connects, saves only the workspace folder and URL, and disconnects", async () => {
  const host = fixture(false);
  const panel = new CloudPanel(document, host);
  document.body.append(panel.element);
  await vi.waitFor(() => expect(button("Sign in")).toBeDefined());
  expect(panel.element.querySelectorAll("input.hilo-field.hilo-field--inline")).toHaveLength(3);
  const advanced = panel.element.querySelector("details");
  if (!advanced) throw Error("Missing Advanced");
  expect(advanced.querySelector("summary .sidebar-chevron svg")).toBeTruthy();
  expect(advanced.open).toBe(false);
  advanced.querySelector("summary")?.click();
  expect(advanced.open).toBe(true);
  const token = document.querySelector<HTMLInputElement>('input[type="password"]');
  if (!token) throw Error("token");
  token.value = "private-test-token";
  button("Connect").click();
  await vi.waitFor(() => expect(button("Disconnect")).toBeDefined());
  expect(host.session).toHaveBeenCalledWith("connect", server, "private-test-token");
  expect(token.value).toBe("");
  expect(JSON.stringify(localStorage)).not.toContain("private-test-token");
  const folder = document.querySelector<HTMLInputElement>('input[aria-label="Output folder"]');
  if (!folder) throw Error("folder");
  folder.value = "../outside";
  folder.dispatchEvent(new Event("change"));
  expect(folder.value).toBe("dist");
  folder.value = "build";
  folder.dispatchEvent(new Event("change"));
  expect(localStorage.getItem("hilo.cloud.folder.v1:/project")).toBe("build");
  button("Disconnect").click();
  await vi.waitFor(() => expect(panel.element.textContent).toContain("Not connected"));
  panel.destroy();
});
it("places Cancel beside Cloud settings and closes Publish without opening settings", async () => {
  const host = fixture(false);
  const cleanup = installPublish(document, document.body, host);
  document.querySelector<HTMLButtonElement>('[aria-label="Publish"]')?.click();
  const dialog = document.querySelector("dialog");
  await vi.waitFor(() => expect(dialog?.textContent).toContain("Connect your account"));
  expect(dialog?.contains(document.activeElement)).toBe(false);
  expect(dialog?.textContent).not.toContain("Close");
  expect(button("Cloud settings").nextElementSibling).toBe(button("Cancel"));
  button("Cancel").click();
  expect(dialog?.open).toBe(false);
  expect(host.settings).not.toHaveBeenCalled();
  cleanup();
});
it("publishes to the displayed target, links the result and restores only earlier builds", async () => {
  const host = fixture(true);
  const cleanup = installPublish(document, document.body, host);
  document.querySelector<HTMLButtonElement>('[aria-label="Publish"]')?.click();
  await vi.waitFor(() => expect(button("Restore")).toBeDefined());
  const target = { tenant: "demo", project: "test-site", workspace: "/project", server };
  button("Publish").click();
  await vi.waitFor(() => expect(button("Open site")).toBeDefined());
  expect(host.deploy).toHaveBeenCalledWith(target, "dist", undefined);
  button("Open site").click();
  expect(host.open).toHaveBeenCalledWith("https://test-site.pages.dev/");
  button("Restore").click();
  expect(host.deploy).toHaveBeenCalledWith(target, "dist", "b".repeat(64));
  cleanup();
});

it("expires folder feedback independently and restarts the delay on replacement", async () => {
  const panel = new CloudPanel(document, fixture(false));
  document.body.append(panel.element);
  await vi.waitFor(() => expect(button("Connect")).toBeDefined());
  const folder = panel.element.querySelector<HTMLInputElement>('[aria-label="Output folder"]');
  if (!folder) throw Error("folder");
  vi.useFakeTimers();
  try {
    const change = (value: string) => {
      folder.value = value;
      folder.dispatchEvent(new Event("change"));
    };
    change("../outside");
    expect(folder.value).toBe("dist");
    expect(panel.element.textContent).toContain("Use a relative folder");
    vi.advanceTimersByTime(5000);
    expect(panel.element.textContent).not.toContain("Use a relative folder");
    change("/tmp");
    folder.dispatchEvent(new Event("input"));
    expect(panel.element.textContent).not.toContain("Use a relative folder");
    button("Connect").click();
    change("../outside");
    vi.advanceTimersByTime(4000);
    change("build");
    vi.advanceTimersByTime(1000);
    expect(panel.element.textContent).not.toContain("Paste the session token");
    expect(panel.element.textContent).toContain("Saved for this workspace.");
    vi.advanceTimersByTime(4000);
    expect(panel.element.textContent).not.toContain("Saved for this workspace.");
    expect(folder.value).toBe("build");
  } finally {
    panel.destroy();
    vi.useRealTimers();
  }
});

it("keeps a slow connection visible until it finishes, then expires its error", async () => {
  const host = fixture(false);
  const panel = new CloudPanel(document, host);
  document.body.append(panel.element);
  await vi.waitFor(() => expect(button("Sign in")).toBeDefined());
  vi.useFakeTimers();
  try {
    let fail!: (error: Error) => void;
    vi.mocked(host.session).mockImplementationOnce(
      () =>
        new Promise((_, reject) => {
          fail = reject;
        }),
    );
    button("Sign in").click();
    vi.advanceTimersByTime(6000);
    expect(panel.element.textContent).toContain("Connecting…");
    fail(new Error("Connection failed"));
    await vi.advanceTimersByTimeAsync(0);
    expect(panel.element.textContent).toContain("Connection failed");
    vi.advanceTimersByTime(5000);
    expect(panel.element.textContent).not.toContain("Connection failed");
    expect(panel.element.textContent).toContain("Not connected");
  } finally {
    panel.destroy();
    vi.useRealTimers();
  }
});
