import type { TauriInvokeCommand } from "../hosts/tauri-binary-host-bridge.js";

export interface FileChannel {
  onmessage: (data: ArrayBuffer) => void;
}

// Tauri orders messages inside a channel, but the command result can arrive
// before its last binary message. Never open a partially received document.
export async function readWorkspaceFile(
  relativePath: string,
  invoke: TauriInvokeCommand,
  chunks: FileChannel,
): Promise<string> {
  const decoder = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true });
  const parts: string[] = [];
  let received = 0;
  let invalid = false;
  let notify: (() => void) | undefined;
  chunks.onmessage = (data) => {
    received += data.byteLength;
    if (!invalid) {
      try {
        parts.push(decoder.decode(data, { stream: true }));
      } catch {
        invalid = true;
      }
    }
    notify?.();
  };
  const result = await invoke<string | { bytes: number }>("read_workspace_file_command", {
    relativePath,
    chunks,
  });
  if (typeof result === "string") return result;
  const expected = result.bytes;
  if (!invalid && received < expected) {
    await new Promise<void>((resolve, reject) => {
      const timer = setTimeout(
        () => reject(new Error("Workspace file transfer timed out")),
        30_000,
      );
      notify = () => {
        if (received < expected && !invalid) return;
        clearTimeout(timer);
        resolve();
      };
    });
  }
  if (invalid) throw new Error("Workspace file is not valid UTF-8");
  if (received !== expected) throw new Error("Workspace file transfer size mismatch");
  parts.push(decoder.decode());
  return parts.join("");
}
