import { afterEach, expect, it, vi } from "vitest";
import { AgentStore } from "../../src/agent/store.js";
import { TranscriptKeeper } from "../../src/agent/transcript/transcript-keeper.js";
import {
  type AgentTranscripts,
  serializeTranscript,
} from "../../src/agent/transcript/transcript.js";

afterEach(() => {
  vi.restoreAllMocks();
  vi.useRealTimers();
});
function setup() {
  const store = new AgentStore(() => undefined);
  const transcripts: AgentTranscripts = {
    load: vi.fn(async () => null),
    save: vi.fn(async () => {}),
    remove: vi.fn(async () => {}),
  };
  const status = vi.fn();
  const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
  const keeper = new TranscriptKeeper(store, transcripts, "chat", "agent", status);
  return { store, transcripts, status, warn, keeper };
}
it("diagnoses load rejection and invalid data without logging backend contents", async () => {
  const s = setup();
  vi.mocked(s.transcripts.load).mockRejectedValueOnce(new Error("secret prompt token source"));
  await s.keeper.restore(() => {});
  vi.mocked(s.transcripts.load).mockResolvedValueOnce("secret invalid transcript");
  await s.keeper.restore(() => {});
  expect(s.warn.mock.calls).toEqual([
    ["[TranscriptKeeper] load failed"],
    ["[TranscriptKeeper] load-invalid failed"],
  ]);
  expect(s.status).not.toHaveBeenCalled();
  await s.keeper.close();
  s.store.dispose();
});
it("reports a failed save once, retries the same content and clears the notice after success", async () => {
  const s = setup();
  s.keeper.changeDraft("private source and conversation");
  vi.mocked(s.transcripts.save).mockRejectedValueOnce(new Error("secret credentials"));
  await s.keeper.flush();
  expect(s.status.mock.calls).toEqual([[true]]);
  expect(s.warn).toHaveBeenCalledExactlyOnceWith("[TranscriptKeeper] save failed");
  await s.keeper.flush();
  expect(s.transcripts.save).toHaveBeenCalledTimes(2);
  expect(s.status.mock.calls).toEqual([[true], [false]]);
  await s.keeper.close();
  s.store.dispose();
});
it("serializes deletion after pending saves and diagnoses removal failure", async () => {
  const s = setup();
  let saved!: () => void;
  vi.mocked(s.transcripts.save).mockImplementationOnce(
    () =>
      new Promise<void>((resolve) => {
        saved = resolve;
      }),
  );
  vi.mocked(s.transcripts.remove).mockRejectedValueOnce(new Error("private path"));
  s.keeper.changeDraft("draft");
  const saving = s.keeper.flush();
  await Promise.resolve();
  s.keeper.discard();
  expect(s.transcripts.remove).not.toHaveBeenCalled();
  saved();
  await saving;
  await s.keeper.flush();
  expect(s.warn).toHaveBeenCalledExactlyOnceWith("[TranscriptKeeper] remove failed");
  expect(s.transcripts.remove).toHaveBeenCalledOnce();
  s.store.dispose();
});
it("does not schedule a timer after teardown while restoration is pending", async () => {
  vi.useFakeTimers();
  const s = setup();
  let loaded!: (value: string | null) => void;
  vi.mocked(s.transcripts.load).mockImplementationOnce(
    () =>
      new Promise((resolve) => {
        loaded = resolve;
      }),
  );
  const restoring = s.keeper.restore(() => {});
  const closing = s.keeper.close();
  loaded(serializeTranscript(s.store.getState(), "agent", "saved draft"));
  await restoring;
  await closing;
  expect(vi.getTimerCount()).toBe(0);
  expect(s.transcripts.save).not.toHaveBeenCalled();
  s.store.dispose();
});
