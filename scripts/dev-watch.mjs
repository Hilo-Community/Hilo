// Development server for the desktop app: Vite plus the two build steps its inputs go through.
//
// The app imports `@hilo/web-ui` and `@hilo/editor-cm6` from their built `dist/` folders
// (compiled TypeScript and the Tailwind stylesheet), so without watchers an edit to either shows
// nothing until someone rebuilds by hand. This starts, side by side:
//   - `tsc -b --watch`: recompiles the TypeScript packages,
//   - `tailwindcss --watch`: regenerates `dist/tailwind.css`,
//   - `vite`: the dev server Tauri points at.
// If any of them exits, the others are stopped too (Tauri then sees the dev server end).
import { spawn, spawnSync } from "node:child_process";
import { existsSync, readdirSync, renameSync, rmSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const shell = process.platform === "win32";

if (process.platform === "win32") {
  // Build the sibling `target/debug/hilo-netguard.exe` binary before Vite opens port 1420 (so
  // Cargo finishes before `tauri dev` starts compiling `Hilo.exe`, with zero lock contention).
  const debugDir = join(root, "target", "debug");
  if (existsSync(debugDir)) {
    for (const name of readdirSync(debugDir)) {
      if (name.startsWith("hilo-netguard.stale-")) {
        try {
          rmSync(join(debugDir, name), { force: true });
        } catch {
          /* Still mapped by an older process; leave until next run. */
        }
      }
    }
  }
  let netguardBuild = spawnSync("cargo", ["build", "--bin", "hilo-netguard"], {
    cwd: root,
    stdio: "inherit",
  });
  const netguardExe = join(debugDir, "hilo-netguard.exe");
  if (netguardBuild.status !== 0 && existsSync(netguardExe)) {
    // Windows NTFS allows renaming a running `.exe` in place even when overwriting fails with
    // `ERROR_ACCESS_DENIED`, letting Cargo link the fresh binary cleanly.
    try {
      renameSync(netguardExe, join(debugDir, `hilo-netguard.stale-${Date.now()}.exe`));
      netguardBuild = spawnSync("cargo", ["build", "--bin", "hilo-netguard"], {
        cwd: root,
        stdio: "inherit",
      });
    } catch {
      /* Fall through to status check below. */
    }
  }
  if (netguardBuild.status !== 0) {
    process.exit(netguardBuild.status ?? 1);
  }
}

// Build the sibling `target/debug/hilo-local-acp[.exe]` adapter binary before Vite opens port 1420.
const localAcpBuild = spawnSync("cargo", ["build", "--bin", "hilo-local-acp"], {
  cwd: root,
  stdio: "inherit",
});
if (localAcpBuild.status !== 0) {
  process.exit(localAcpBuild.status ?? 1);
}

const jobs = [
  { name: "tsc", args: ["exec", "tsc", "-b", "--watch", "--preserveWatchOutput"], cwd: root },
  {
    name: "css",
    args: [
      "exec",
      "tailwindcss",
      "-i",
      "./src/theme/tailwind.css",
      "-o",
      "./dist/tailwind.css",
      "--watch=always",
    ],
    cwd: resolve(root, "apps/web-ui"),
  },
  {
    name: "vite",
    args: ["exec", "vite", "--host", "127.0.0.1", "--port", "1420", "--strictPort"],
    cwd: resolve(root, "apps/desktop-tauri"),
  },
];

const children = jobs.map((job) => {
  const child = spawn("pnpm", job.args, { cwd: job.cwd, stdio: "inherit", shell });
  child.on("exit", (code, signal) => {
    if (!stopping) {
      console.error(`[dev-watch] ${job.name} stopped (${signal ?? code}); stopping the rest`);
      stop(code ?? 1);
    }
  });
  return child;
});

let stopping = false;
function stop(code = 0) {
  if (stopping) return;
  stopping = true;
  for (const child of children) child.kill("SIGTERM");
  setTimeout(() => process.exit(code), 500).unref();
}
for (const signal of ["SIGINT", "SIGTERM", "SIGHUP"]) process.on(signal, () => stop(0));
