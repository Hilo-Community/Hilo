import { expect, it } from "vitest";
import type { TauriInvokeCommand } from "../../src/hosts/tauri-binary-host-bridge.js";
import { type FileChannel, readWorkspaceFile } from "../../src/workspace/workspace-reader.js";

it("reads an empty workspace file", async () => {
  const channel: FileChannel = { onmessage: () => {} };
  const invoke = async () => ({ bytes: 0 });

  await expect(readWorkspaceFile("empty.txt", invoke as TauriInvokeCommand, channel)).resolves.toBe(
    "",
  );
});

it("preserves BOM and split UTF-8 when the last chunk arrives after the command", async () => {
  const channel: FileChannel = { onmessage: () => {} };
  const text = "\uFEFFa🥝\r\n漢";
  const data = new TextEncoder().encode(text);
  const invoke = async () => {
    channel.onmessage(data.slice(0, 6).buffer);
    setTimeout(() => channel.onmessage(data.slice(6).buffer), 0);
    return { bytes: data.length };
  };
  expect(await readWorkspaceFile("a.txt", invoke as TauriInvokeCommand, channel)).toBe(text);
});

it("rejects malformed or cut off UTF-8 instead of silently replacing bytes", async () => {
  for (const byte of [0xff, 0xe2]) {
    const channel: FileChannel = { onmessage: () => {} };
    const invoke = async () => {
      channel.onmessage(new Uint8Array([byte]).buffer);
      return { bytes: 1 };
    };
    await expect(
      readWorkspaceFile("a.txt", invoke as TauriInvokeCommand, channel),
    ).rejects.toThrow();
  }
});

it("waits through multiple partial chunks delivered after the command result", async () => {
  const channel: FileChannel = { onmessage: () => {} };
  const invoke = async () => ({ bytes: 3 });
  let done = false;
  const reading = readWorkspaceFile("a.txt", invoke as TauriInvokeCommand, channel).then((text) => {
    done = true;
    return text;
  });
  await Promise.resolve();
  channel.onmessage(new Uint8Array([97]).buffer);
  await Promise.resolve();
  expect(done).toBe(false);
  channel.onmessage(new Uint8Array([98]).buffer);
  await Promise.resolve();
  expect(done).toBe(false);
  channel.onmessage(new Uint8Array([99]).buffer);
  expect(await reading).toBe("abc");
});
