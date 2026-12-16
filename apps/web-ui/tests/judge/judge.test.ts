// @vitest-environment happy-dom
import {
  HiloEditorView,
  InMemoryBinaryHostBridge,
  decodeEditorTransactionBinary,
} from "@hilo/editor-cm6";
import type { EditorTransaction } from "@hilo/protocol-types";
import { describe, expect, it, vi } from "vitest";
import type { ChatNote } from "../../src/agent/panel.js";
import { ChangesView } from "../../src/agent/views/changes-view.js";
import { CockpitDomController, createCockpitStoreBundle } from "../../src/index.js";
import { JudgeController } from "../../src/judge/controller.js";
import { JudgeReviewPanel, type ReviewPanelActions } from "../../src/judge/review-panel.js";
import type { AcceptResponse, JudgeEvent, JudgeHost, JudgeReview } from "../../src/judge/types.js";

const BASE = "export function sub(a: number, b: number): number {\n  return a - b;\n}\n";
const PROPOSED = "export function sub(a: number, b: number): number {\n  return -(b - a);\n}\n";

const settle = async () => {
  for (let i = 0; i < 20; i++) await Promise.resolve();
};

function review(overrides: Partial<JudgeReview> = {}): JudgeReview {
  return {
    reviewId: "review-1",
    agentId: 1,
    verdict: "ValidatedGreen",
    attempts: 2,
    status: "Pending",
    stopped: null,
    files: [{ path: "src/money.ts", base_text: BASE, proposed_text: PROPOSED }],
    steps: [
      { kind: "ImpactedTests", passed: true, exitCode: 0, durationMs: 412 },
      { kind: "Lint", passed: true, exitCode: 0, durationMs: 30 },
    ],
    diagnostics: [],
    preview: null,
    ...overrides,
  };
}

const button = (root: HTMLElement, text: string) =>
  [...root.querySelectorAll("button")].find((b) => b.textContent === text) as HTMLButtonElement;

function actions(accept: () => Promise<AcceptResponse>): ReviewPanelActions & {
  calls: string[];
} {
  const calls: string[] = [];
  return {
    calls,
    accept: async (path) => {
      calls.push(`accept:${path}`);
      return accept();
    },
    reject: async () => {
      calls.push("reject");
    },
    rejectFile: async (path) => {
      calls.push(`rejectFile:${path}`);
    },
    comment: (note) => {
      calls.push(`comment:${note.path}:${note.line}:${note.text}`);
      return () => calls.push(`uncomment:${note.line}`);
    },
    close: () => calls.push("close"),
  };
}

describe("JudgeReviewPanel (LOT-015)", () => {
  it("accepts one review as a batch and stops at a conflicting file", async () => {
    const files = ["a.ts", "b.ts", "c.ts"].map((path) => ({
      path,
      base_text: BASE,
      proposed_text: PROPOSED,
    }));
    let accepted = 0;
    const recorded = actions(async () =>
      ++accepted === 1
        ? { type: "apply", baseRevision: 0, changes: [], state: "ReviewYellow", taskId: "task" }
        : {
            type: "conflict",
            path: "b.ts",
            reason: "changed",
            baseText: BASE,
            currentText: `${BASE}// mine\n`,
            proposedText: PROPOSED,
          },
    );
    const panel = new JudgeReviewPanel(document, review({ files, terminalPatch: true }), recorded);
    panel.addReview(review({ reviewId: "another" }));
    expect(panel.fileElement("a.ts")?.querySelector(".hilo-judge-diff-add")).toBeNull();
    button(panel.element, "Accept 3 files").click();
    await settle();
    expect(recorded.calls).toEqual(["accept:a.ts", "accept:b.ts"]);
    expect([...panel.fileChanges.keys()]).toEqual(["b.ts", "c.ts", "src/money.ts"]);
    expect(panel.fileElement("b.ts")?.dataset.state).toBe("conflict");
    panel.destroy();
  });

  it("says under a file why it could not be verified, and nothing for a verified one", () => {
    const note = (filePath: string, message: string) => ({
      filePath,
      line: 1,
      column: 1,
      source: "Compiler" as const,
      code: "unchecked",
      message,
    });
    const panel = new JudgeReviewPanel(
      document,
      review({
        verdict: "ReviewYellow",
        files: [
          { path: "src/main.cpp", base_text: "int a = 1;", proposed_text: "int a = 2;" },
          { path: "tool.py", base_text: "x = 1\n", proposed_text: "x = 2\n" },
          { path: "src/money.ts", base_text: BASE, proposed_text: PROPOSED },
        ],
        diagnostics: [
          note("", "The C++ check could not run (/usr/bin/clang++): these files were not checked."),
          note("tool.py", "No Python checker was found (python3, python). Install Python 3."),
          note("tool.py", "No Python checker was found (python3, python). Install Python 3."),
          // An error of the code is not a note: the review never lists the evidence.
          { ...note("src/money.ts", "expected 7 to be 3"), code: "test-failed" },
        ],
      }),
      actions(async () => ({ type: "closed" }) as unknown as AcceptResponse),
    );
    const notes = (path: string) =>
      [...(panel.fileElement(path)?.querySelectorAll(".hilo-judge-file-note-text") ?? [])].map(
        (item) => item.textContent,
      );
    // A note about no file in particular goes with the first file.
    expect(notes("src/main.cpp")).toEqual([
      "The C++ check could not run (/usr/bin/clang++): these files were not checked.",
    ]);
    expect(notes("tool.py")).toEqual([
      "No Python checker was found (python3, python). Install Python 3.",
    ]);
    expect(notes("src/money.ts")).toEqual([]);
    const list = panel.fileElement("tool.py")?.querySelector(".hilo-judge-file-notes");
    expect(list?.getAttribute("role")).toBe("note");
    // The note sits between the file's header and its diff.
    expect(list?.previousElementSibling?.className).toBe("hilo-judge-file-header");
  });

  it("stacks every file as its own diff, with both line numbers and folded context", () => {
    const panel = new JudgeReviewPanel(
      document,
      review({
        files: [
          { path: "src/money.ts", base_text: BASE, proposed_text: PROPOSED },
          { path: "src/main.cpp", base_text: "int a = 1;", proposed_text: "int a = 2;" },
        ],
      }),
      actions(async () => {
        throw new Error("Unexpected acceptance");
      }),
      "src/main.cpp",
    );
    expect(panel.selectedPath).toBe("src/main.cpp");
    // A diff of its own: no editor in the review.
    expect(panel.element.querySelector(".cm-editor")).toBeNull();
    const files = [...panel.element.querySelectorAll<HTMLElement>(".hilo-judge-file")];
    expect(files.map((file) => file.dataset.path)).toEqual(["src/money.ts", "src/main.cpp"]);
    const cpp = panel.fileElement("src/main.cpp") as HTMLElement;
    expect(cpp.querySelector(".hilo-judge-file-name")?.textContent).toBe("main.cpp");
    expect(cpp.querySelector<HTMLButtonElement>(".hilo-judge-file-toggle")?.title).toBe(
      "src/main.cpp",
    );
    expect(cpp.querySelector(".hilo-judge-file-stats")?.textContent).toBe("+1−1");
    const rows = [...cpp.querySelectorAll<HTMLElement>(".hilo-judge-diff-row")].map((row) => [
      row.dataset.kind,
      ...[...row.querySelectorAll(".hilo-judge-diff-num")].map((cell) => cell.textContent),
      row.querySelector(".hilo-judge-diff-code")?.textContent,
    ]);
    expect(rows).toEqual([
      ["-", "1", "", "int a = 1;"],
      ["+", "", "1", "int a = 2;"],
    ]);
    const toggle = cpp.querySelector<HTMLButtonElement>(".hilo-judge-file-toggle");
    toggle?.click();
    expect(cpp.querySelector<HTMLElement>(".hilo-judge-diff-body")?.hidden).toBe(true);
    expect(panel.selectFile("src/main.cpp")).toBe(true);
    expect(cpp.querySelector<HTMLElement>(".hilo-judge-diff-body")?.hidden).toBe(false);
    expect(panel.selectFile("src/other.ts")).toBe(false);

    // Long unchanged runs fold into a row that shows them on click.
    const long = Array.from({ length: 20 }, (_, i) => `line ${i + 1}`);
    const changed = [...long];
    changed[10] = "line 11 changed";
    const folded = new JudgeReviewPanel(
      document,
      review({
        files: [{ path: "a.txt", base_text: long.join("\n"), proposed_text: changed.join("\n") }],
      }),
      actions(async () => {
        throw new Error("Unexpected acceptance");
      }),
    );
    const gaps = [...folded.element.querySelectorAll<HTMLButtonElement>(".hilo-judge-diff-gap")];
    expect(gaps.map((gap) => [gap.dataset.position, gap.textContent])).toEqual([
      ["start", "7 unchanged lines"],
      ["end", "Show more lines"],
    ]);
    gaps[0]?.click();
    expect(folded.element.querySelector(".hilo-judge-diff-gap")?.textContent).toBe(
      "Show more lines",
    );
    expect(
      folded.element.querySelector(".hilo-judge-diff-row .hilo-judge-diff-code")?.textContent,
    ).toBe("line 1");
    panel.destroy();
    folded.destroy();
  });

  it("shows only the diff and the decisions, and sends each decision", async () => {
    const hostile = '<img src=x onerror="alert(1)">';
    const recorded = actions(async () => ({
      type: "apply",
      taskId: "t",
      baseRevision: 0,
      changes: [],
      state: "ValidatedGreen",
    }));
    const panel = new JudgeReviewPanel(
      document,
      review({
        verdict: "FailedRed",
        stopped: "SameFailureRepeated",
        steps: [{ kind: "ImpactedTests", passed: false, exitCode: 1, durationMs: 400 }],
        diagnostics: [
          {
            filePath: "src/money.test.ts",
            line: 1,
            column: 1,
            source: "TestRunner",
            code: "test-failed",
            message: `subtracts: expected 7 to be 3 ${hostile}`,
          },
        ],
      }),
      recorded,
    );
    document.body.append(panel.element);
    const root = panel.element;
    // Only the files and the decisions: no state badge, evidence or notice above the diff.
    expect(root.querySelector(".hilo-judge-badge")).toBeNull();
    expect(root.querySelector(".hilo-judge-diagnostic")).toBeNull();
    expect(root.querySelector(".hilo-judge-close")).toBeNull();
    expect(root.querySelector("img")).toBeNull();
    expect(root.firstElementChild?.className).toBe("hilo-judge-conflict");
    const added = root.querySelector('.hilo-judge-diff-row[data-kind="+"] .hilo-judge-diff-code');
    expect(added?.textContent).toBe("  return -(b - a);");

    // No bar of buttons under the diff: each file decides on its own row.
    expect(root.querySelector(".hilo-judge-actions")).toBeNull();
    expect(button(root, "Request Adjustment")).toBeUndefined();

    // The "+" of a line opens a note under it, sent to the agent with the line it is about.
    const row = root.querySelector<HTMLElement>('.hilo-judge-diff-row[data-kind="+"]');
    const openNote = () => {
      row?.querySelector<HTMLButtonElement>(".hilo-judge-diff-add")?.click();
      return root.querySelector<HTMLFormElement>("form.hilo-judge-comment");
    };
    const pressEscape = (target: Element | null | undefined) =>
      target?.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", cancelable: true }));
    const pressOutside = () =>
      document.body.dispatchEvent(new Event("pointerdown", { bubbles: true }));
    // Esc and a press outside close an empty note; a written one stays until its `✕`.
    pressEscape(openNote()?.querySelector("textarea"));
    expect(root.querySelector("form.hilo-judge-comment")).toBeNull();
    openNote();
    pressOutside();
    expect(root.querySelector("form.hilo-judge-comment")).toBeNull();
    const draft = openNote();
    const draftInput = draft?.querySelector("textarea") as HTMLTextAreaElement;
    draftInput.value = "draft";
    pressEscape(draftInput);
    pressOutside();
    expect(draft?.isConnected).toBe(true);
    draft?.querySelector<HTMLButtonElement>(".hilo-judge-comment-remove")?.click();
    expect(root.querySelector("form.hilo-judge-comment")).toBeNull();

    const composer = openNote();
    expect(row?.nextElementSibling).toBe(composer);
    expect(composer?.querySelector(".hilo-judge-comment-label")?.textContent).toBe("Line 2");
    const input = composer?.querySelector("textarea") as HTMLTextAreaElement;
    expect(document.activeElement).toBe(input);
    input.value = "Keep the original formula";
    input.dispatchEvent(new Event("input"));
    composer?.dispatchEvent(new Event("submit", { cancelable: true }));
    await settle();
    // The note stays under its line, marked as added to the next chat message.
    const noted = root.querySelector<HTMLElement>('.hilo-judge-comment[data-state="added"]');
    expect(row?.nextElementSibling).toBe(noted);
    expect(noted?.querySelector(".hilo-judge-comment-label")?.textContent).toBe(
      "Line 2 · Added to the request",
    );
    expect(noted?.querySelector(".hilo-judge-comment-text")?.textContent).toBe(
      "Keep the original formula",
    );
    noted?.querySelector<HTMLButtonElement>(".hilo-judge-comment-remove")?.click();
    expect(root.querySelector(".hilo-judge-comment")).toBeNull();

    const file = (path: string) => panel.fileElement(path) as HTMLElement;
    file("src/money.ts").querySelector<HTMLButtonElement>(".hilo-judge-file-accept")?.click();
    await settle();
    expect(recorded.calls).toEqual([
      "comment:src/money.ts:2:Keep the original formula",
      "uncomment:2",
      "accept:src/money.ts",
    ]);
    expect(panel.fileChanges.has("src/money.ts")).toBe(false);
    expect(file("src/money.ts").dataset.state).toBe("accepted");
    expect(
      file("src/money.ts").querySelector<HTMLButtonElement>(".hilo-judge-file-accept")?.disabled,
    ).toBe(true);
    expect(
      file("src/money.ts").querySelector<HTMLButtonElement>(".hilo-judge-file-reject")?.disabled,
    ).toBe(true);
    panel.destroy();

    // The ✕ of a file rejects that file only.
    const two = actions(async () => {
      throw new Error("Unexpected acceptance");
    });
    const pair = new JudgeReviewPanel(
      document,
      review({
        files: [
          { path: "a.ts", base_text: "a\n", proposed_text: "b\n" },
          { path: "b.ts", base_text: "c\n", proposed_text: "d\n" },
        ],
      }),
      two,
    );
    pair.fileElement("a.ts")?.querySelector<HTMLButtonElement>(".hilo-judge-file-reject")?.click();
    await settle();
    expect(two.calls).toEqual(["rejectFile:a.ts"]);
    expect(
      [...pair.element.querySelectorAll<HTMLElement>(".hilo-judge-file")].map(
        (f) => f.dataset.path,
      ),
    ).toEqual(["b.ts"]);
    expect(pair.fileChanges.has("a.ts")).toBe(false);
    pair.destroy();
  });

  it("shows a conflict between the user's text and the verified change, and cannot accept it", async () => {
    const current = BASE.replace("a - b;", "a - b + 0; // mine");
    const panel = new JudgeReviewPanel(
      document,
      review(),
      actions(async () => ({
        type: "conflict",
        path: "src/money.ts",
        reason: "changed",
        baseText: BASE,
        currentText: current,
        proposedText: PROPOSED,
      })),
    );
    document.body.append(panel.element);
    const accept = () =>
      panel.element.querySelector<HTMLButtonElement>(
        ".hilo-judge-file-accept",
      ) as HTMLButtonElement;
    accept().click();
    await settle();
    const notice = panel.element.querySelector<HTMLElement>(".hilo-judge-conflict");
    expect(notice?.hidden).toBe(false);
    expect(notice?.getAttribute("role")).toBe("alert");
    const file = panel.fileElement("src/money.ts") as HTMLElement;
    expect(file.dataset.state).toBe("conflict");
    expect(
      file.querySelector('.hilo-judge-diff-row[data-kind="-"] .hilo-judge-diff-code')?.textContent,
    ).toBe("  return a - b + 0; // mine");
    expect(accept().disabled).toBe(true);
    expect(
      panel.element.querySelector<HTMLButtonElement>(".hilo-judge-file-reject")?.disabled,
    ).toBe(false);
    panel.destroy();
  });
});

/** A Judge host whose events the test sends. */
function fakeHost(accept: (documentId: string, generation: number) => AcceptResponse) {
  let listener: ((event: JudgeEvent) => void) | null = null;
  const host: JudgeHost & { accepted: Array<[string, string, string, number]> } = {
    accepted: [],
    listen: async (next) => {
      listener = next;
      return () => {
        listener = null;
      };
    },
    reviews: async () => [],
    accept: async (reviewId, path, documentId, generation) => {
      host.accepted.push([reviewId, path, documentId, generation]);
      return accept(documentId, generation);
    },
    reject: vi.fn(async () => {}),
    rejectFile: vi.fn(async () => {}),
    adjust: vi.fn(async () => {}),
    documentStates: async () => [],
  };
  return { host, emit: (event: JudgeEvent) => listener?.(event) };
}

class RecordingBridge extends InMemoryBinaryHostBridge {
  readonly sent: EditorTransaction[] = [];
  override sendBinaryTransaction(payload: Uint8Array): void {
    this.sent.push(decodeEditorTransactionBinary(payload));
    super.sendBinaryTransaction(payload);
  }
}

describe("JudgeController (LOT-015)", () => {
  it("accepts through the singleton editor as an agent edit and draws the Host's states", async () => {
    const bridge = new RecordingBridge();
    const editor = new HiloEditorView({
      initialDocumentId: "src/money.ts",
      initialContent: BASE,
      ipcChannel: bridge,
    });
    const container = document.createElement("div");
    document.body.append(container);
    editor.mount(container);
    const from = BASE.indexOf("a - b");
    const { host, emit } = fakeHost(() => ({
      type: "apply",
      taskId: "task-1",
      baseRevision: 0,
      changes: [{ from, to: from + 5, insert: "-(b - a)" }],
      state: "ValidatedGreen",
    }));
    const banner = document.createElement("div");
    const shown: HTMLElement[] = [];
    let closed = 0;
    const opened: string[] = [];
    const controller = new JudgeController(document, {
      host,
      editorView: editor,
      banner,
      workspaceRoot: () => "/active-workspace",
      showReview: (element) => shown.push(element),
      closeReview: () => {
        closed += 1;
      },
      openFile: async (path) => {
        opened.push(path);
      },
    });
    await controller.start();

    emit({ type: "verifying", agentId: 1, attempt: 1 });
    expect(banner.hidden).toBe(false);
    expect(banner.textContent).toContain("verifying attempt 1");
    emit({ type: "firstVerdict", agentId: 1, attempt: 1, state: "ReviewYellow", elapsedMs: 342 });
    expect(banner.textContent).toContain("first check passed (0.3 s). Verification continues");
    emit({ type: "firstVerdict", agentId: 1, attempt: 1, state: "FailedRed", elapsedMs: 412 });
    expect(banner.textContent).toContain("✕ Failed on the first check (0.4 s)");
    emit({
      type: "reviewReady",
      review: review({ reviewId: "foreign", workspaceRoot: "/other-workspace" }),
    });
    expect(shown).toHaveLength(0);
    emit({
      type: "reviewReady",
      review: review({ workspaceRoot: "/active-workspace", chatId: "chat-1" }),
    });
    expect(shown).toHaveLength(1);
    expect(banner.hidden).toBe(true);

    const changes = [
      {
        path: "src/money.ts",
        added: 1,
        removed: 1,
        preview: { oldText: BASE, newText: PROPOSED, added: 1, removed: 1, lines: [] },
      },
    ];
    expect(controller.openChatReview("other-chat", changes)).toBe(false);
    expect(shown).toHaveLength(1);
    expect(controller.openChatReview("chat-1", changes)).toBe(true);
    expect(shown).toHaveLength(2);
    const turn = new ChangesView(document);
    const turnCard = turn.update(changes, () => {});
    const refreshTurn = () =>
      turn.refreshReviewAction((files) => controller.hasChatReview("chat-1", files));
    refreshTurn();
    expect(turnCard.querySelector(".hilo-agent-review")?.textContent).toBe("Review");

    const panel = controller.getPanel();
    expect(panel).not.toBeNull();
    panel?.element.querySelector<HTMLButtonElement>(".hilo-judge-file-accept")?.click();
    await settle();
    expect(opened).toEqual(["src/money.ts"]);
    expect(host.accepted).toEqual([["review-1", "src/money.ts", "src/money.ts", 1]]);
    expect(editor.getDocumentText()).toBe(PROPOSED);
    expect(bridge.sent.at(-1)?.origin).toEqual({ Agent: { task_id: "task-1" } });
    refreshTurn();
    expect(turnCard.querySelector(".hilo-agent-review")?.textContent).toBe("View diff");
    expect(controller.openChatReview("chat-1", changes)).toBe(false);
    expect(shown).toHaveLength(2);

    emit({
      type: "states",
      documentId: "src/money.ts",
      sessionGeneration: 1,
      contentHash: "h",
      decorations: [{ fromLine: 1, toLine: 3, state: "ValidatedGreen", snapshotHash: "h" }],
    });
    expect(editor.getDecorations()).toEqual([
      { fromLine: 1, toLine: 3, state: "ValidatedGreen", snapshotHash: "h" },
    ]);
    // Another document's states are not drawn on this one.
    emit({
      type: "states",
      documentId: "src/other.ts",
      sessionGeneration: 1,
      contentHash: "x",
      decorations: [{ fromLine: 1, toLine: 1, state: "FailedRed", snapshotHash: "x" }],
    });
    expect(editor.getDecorations()[0]?.state).toBe("ValidatedGreen");

    emit({ type: "reviewClosed", reviewId: "review-1", status: "Accepted" });
    expect(controller.getPanel()).toBeNull();
    expect(closed).toBe(1);
    expect(editor.getStoreSnapshot().mountCount).toBe(1);
    controller.dispose();
    editor.destroy();
  });
});

describe("JudgeReviewPanel grouped by chat (LOT-015)", () => {
  it("shows each file beside its chat title and keeps chat groups in place", () => {
    const change = (id: string, chatId: string | null, path: string) =>
      review({
        reviewId: id,
        chatId,
        files: [{ path, base_text: "a\n", proposed_text: "b\n" }],
      });
    const panel = new JudgeReviewPanel(document, change("r1", "chat-a", "src/01.cpp"), {
      ...actions(async () => {
        throw new Error("Unexpected acceptance");
      }),
      chatTitle: (chatId) => (chatId === "chat-a" ? "GitHub Copilot" : undefined),
    });
    const groups = () =>
      [...panel.element.querySelectorAll<HTMLElement>(".hilo-judge-group")].map((group) =>
        [...group.querySelectorAll(".hilo-judge-file-toggle")].map((file) => file.textContent),
      );
    expect(groups()).toEqual([["01.cpp · GitHub Copilot"]]);
    const toggle = panel.element.querySelector<HTMLElement>(".hilo-judge-file-toggle");
    expect(toggle?.querySelectorAll("svg")).toHaveLength(1);
    expect(toggle?.title).toBe("src/01.cpp · GitHub Copilot");
    expect(panel.element.querySelector(".hilo-judge-group-heading")).toBeNull();

    panel.addReview(change("r2", "chat-b", "03.cpp"));
    panel.addReview(change("r3", "chat-a", "02.cpp"));
    panel.addReview(change("r4", null, "04.cpp"));
    expect(groups()).toEqual([
      ["01.cpp · GitHub Copilot", "02.cpp · GitHub Copilot"],
      ["03.cpp"],
      ["04.cpp"],
    ]);
    expect(
      panel.fileElement("03.cpp")?.querySelector<HTMLElement>(".hilo-judge-file-source")?.hidden,
    ).toBe(true);
    // A newer version of a change stays where it was.
    panel.addReview(change("r1", "chat-a", "src/01.cpp"));
    expect(groups()[0]).toEqual(["01.cpp · GitHub Copilot", "02.cpp · GitHub Copilot"]);
    panel.removeReview("r2");
    panel.removeReview("r4");
    expect(groups()).toEqual([["01.cpp · GitHub Copilot", "02.cpp · GitHub Copilot"]]);
    panel.destroy();
  });
});

describe("JudgeController with several pending changes (LOT-015)", () => {
  it("shows every pending change together and drops only the one the Host closes", async () => {
    const editor = new HiloEditorView({
      initialDocumentId: "01.cpp",
      initialContent: "int a;\n",
      ipcChannel: new InMemoryBinaryHostBridge(),
    });
    const { host, emit } = fakeHost(() => ({
      type: "apply",
      taskId: "t",
      baseRevision: 0,
      changes: [],
      state: "ValidatedGreen",
    }));
    const change = (id: string, path: string) =>
      review({
        reviewId: id,
        files: [{ path, base_text: "int a;\n", proposed_text: "int b;\n" }],
      });
    // A restart restores every change still pending, not only the first.
    host.reviews = async () => [change("r1", "02.2.cpp"), change("r2", "01.cpp")];
    const shown: HTMLElement[] = [];
    let closed = 0;
    const controller = new JudgeController(document, {
      host,
      editorView: editor,
      banner: document.createElement("div"),
      showReview: (element) => shown.push(element),
      closeReview: () => {
        closed += 1;
      },
      openFile: async () => {},
    });
    await controller.start();
    const paths = () =>
      [
        ...(controller.getPanel()?.element.querySelectorAll<HTMLElement>(".hilo-judge-file") ?? []),
      ].map((file) => file.dataset.path);
    expect(paths()).toEqual(["02.2.cpp", "01.cpp"]);

    emit({ type: "reviewReady", review: change("r3", "03.cpp") });
    expect(paths()).toEqual(["02.2.cpp", "01.cpp", "03.cpp"]);
    // A newer version of a change shown replaces it in place.
    emit({ type: "reviewReady", review: change("r2", "01.cpp") });
    expect(paths()).toEqual(["02.2.cpp", "01.cpp", "03.cpp"]);
    expect(new Set(shown).size).toBe(1);

    emit({ type: "reviewClosed", reviewId: "r1", status: "Rejected" });
    expect(paths()).toEqual(["01.cpp", "03.cpp"]);
    expect(controller.getPanel()?.fileChanges.has("02.2.cpp")).toBe(false);
    emit({ type: "reviewClosed", reviewId: "r2", status: "Rejected" });
    emit({ type: "reviewClosed", reviewId: "r3", status: "Rejected" });
    expect(controller.getPanel()).toBeNull();
    expect(closed).toBe(1);
    controller.dispose();
    editor.destroy();
  });
});

describe("JudgeController notes on a restored change (LOT-015)", () => {
  it("adds the note of a line to the active chat's next message", async () => {
    const editor = new HiloEditorView({
      initialDocumentId: "01.cpp",
      initialContent: "int a;\n",
      ipcChannel: new InMemoryBinaryHostBridge(),
    });
    const { host } = fakeHost(() => ({
      type: "apply",
      taskId: "t",
      baseRevision: 0,
      changes: [],
      state: "ValidatedGreen",
    }));
    // A change restored after a restart has no agent session (agentId 0).
    host.reviews = async () => [
      review({
        reviewId: "restored",
        agentId: 0,
        files: [{ path: "01.cpp", base_text: "int a;\n", proposed_text: "int b;\n" }],
      }),
    ];
    const attached: ChatNote[] = [];
    let chatOpen = false;
    let shown = 0;
    const controller = new JudgeController(document, {
      host,
      editorView: editor,
      banner: document.createElement("div"),
      showReview: () => {
        shown += 1;
      },
      closeReview: () => {},
      openFile: async () => {},
      attachToAgentChat: (note) => {
        if (!chatOpen) return null;
        attached.push(note);
        return () => {};
      },
    });
    await controller.start();
    const root = controller.getPanel()?.element as HTMLElement;
    document.body.append(root);
    const note = async () => {
      root
        .querySelector<HTMLElement>('.hilo-judge-diff-row[data-kind="+"]')
        ?.querySelector<HTMLButtonElement>(".hilo-judge-diff-add")
        ?.click();
      const composer = root.querySelector<HTMLFormElement>("form.hilo-judge-comment");
      const input = composer?.querySelector("textarea") as HTMLTextAreaElement;
      input.value = "use long long";
      composer?.dispatchEvent(new Event("submit", { cancelable: true }));
      await settle();
    };
    // No agent chat open: the note stays in its box and says why.
    await note();
    expect(root.querySelector(".hilo-judge-status")?.textContent).toContain("Open an agent chat");
    expect(root.querySelector("form.hilo-judge-comment")).not.toBeNull();
    chatOpen = true;
    await note();
    expect(attached.map((entry) => [entry.label, entry.text, entry.prompt])).toEqual([
      ["01.cpp:1", "use long long", "In 01.cpp, line 1 (`int b;`):\nuse long long"],
    ]);
    expect(root.querySelector('[data-state="added"]')).not.toBeNull();
    expect(host.reject).not.toHaveBeenCalled();
    // Its card in the chat leads back to the note, in the Changes tab.
    const shownBefore = shown;
    attached[0]?.onOpen?.();
    expect(shown).toBe(shownBefore + 1);
    expect(root.querySelector('[data-state="added"]')?.classList.contains("is-revealed")).toBe(
      true,
    );
    // Sent with the next message: the note leaves the diff, the change stays to decide.
    attached[0]?.onSent?.();
    expect(root.querySelector('[data-state="added"]')).toBeNull();
    expect(host.reject).not.toHaveBeenCalled();
    expect(controller.getPanel()?.fileChanges.has("01.cpp")).toBe(true);
    controller.dispose();
    editor.destroy();
    root.remove();
  });
});

describe("Judge review in the mounted cockpit (LOT-015)", () => {
  it("shows the review in its own view beside the mounted editor, which it never decorates", async () => {
    const root = document.createElement("div");
    document.body.append(root);
    const stores = createCockpitStoreBundle();
    stores.setFileTree(
      ["01.cpp", "02.cpp", "03.cpp"].map((path) => ({
        path,
        name: path,
        depth: 0,
        isDirectory: false,
        validationState: "UnchangedBlue",
      })),
    );
    const editor = new HiloEditorView({
      initialDocumentId: "src/file.ts",
      initialContent: "const a = 1;",
      ipcChannel: new InMemoryBinaryHostBridge(),
    });
    const { host, emit } = fakeHost(() => ({
      type: "apply",
      taskId: "t",
      baseRevision: 0,
      changes: [],
      state: "ValidatedGreen",
    }));
    const cockpit = new CockpitDomController({
      rootContainer: root,
      stores,
      editorView: editor,
      judgeHost: host,
      readWorkspaceFile: async (path) => {
        if (path === "01.cpp") return "int a;\n";
        if (path === "02.cpp") return "int x;\nint y;\n";
        return "int z;\n";
      },
    });
    await settle();
    const instance = editor.getEditorView();
    const parent = instance.dom.parentElement as HTMLElement;
    emit({
      type: "reviewReady",
      review: review({
        files: [
          { path: "01.cpp", base_text: "int a;\n", proposed_text: "int b;\nint c;\n" },
          { path: "02.cpp", base_text: "int x;\nint y;\n", proposed_text: "int x;\n" },
        ],
      }),
    });
    await settle();
    const reviewHost = root.querySelector<HTMLElement>(".hilo-zone-4-review-host");
    const tabs = () =>
      [...root.querySelectorAll<HTMLElement>(".hilo-zone-4-header .hilo-header-tab")].map((tab) => [
        tab.textContent,
        tab.getAttribute("aria-selected"),
      ]);
    const first = stores.inspectorStore.getState().activeDocumentId.split("/").pop();
    const changesTab = () =>
      root.querySelector<HTMLElement>('.hilo-zone-4-header [data-review-tab="true"]');
    expect(tabs()).toEqual([[first, "true"]]);
    expect(reviewHost?.hidden).toBe(true);
    expect(changesTab()).toBeNull();
    root.querySelector<HTMLButtonElement>(".hilo-inspector-toggle")?.click();
    root.querySelector<HTMLButtonElement>(".hilo-inspector-launcher button")?.click();
    expect(stores.activityStore.getState().inspectorOpen).toBe(true);
    expect(changesTab()?.textContent).toBe("Changes 2");
    expect(changesTab()?.getAttribute("aria-selected")).toBe("true");
    expect(reviewHost?.hidden).toBe(false);
    expect(parent.style.display).toBe("none");
    expect(reviewHost?.querySelector(".cm-editor")).toBeNull();
    expect(instance.dom.querySelector(".cm-deletedChunk")).toBeNull();
    expect(editor.getStoreSnapshot().revision).toBe(0);
    expect(instance.dom.parentElement).toBe(parent);

    const changeRow = (path: string) =>
      root.querySelector<HTMLElement>(
        `.hilo-zone-4-changes-tree [role="treeitem"][data-path="${path}"]`,
      );
    expect(changeRow("01.cpp")?.querySelector("[data-change]")?.getAttribute("data-change")).toBe(
      "added",
    );
    expect(changeRow("02.cpp")?.querySelector("[data-change]")?.getAttribute("data-change")).toBe(
      "removed",
    );
    expect(changeRow("03.cpp")).toBeNull();
    changeRow("02.cpp")?.focus();
    changeRow("02.cpp")?.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter" }));
    await settle();
    expect(changeRow("02.cpp")?.getAttribute("aria-selected")).toBe("true");
    expect(document.activeElement).toBe(changeRow("02.cpp"));
    expect(reviewHost?.querySelector('[data-path="02.cpp"]')?.getAttribute("data-selected")).toBe(
      "true",
    );

    root.querySelector<HTMLElement>(".hilo-zone-4-header .hilo-header-tab")?.click();
    expect(parent.style.display).toBe("block");
    expect(tabs()).toEqual([
      [first, "true"],
      ["Changes 2", "false"],
    ]);
    const editorRow = root.querySelector<HTMLElement>(
      '.hilo-zone-4-tree-column:not(.hilo-zone-4-changes-tree) [role="treeitem"][data-path="03.cpp"]',
    );
    editorRow?.click();
    await settle();
    expect(editor.getDocumentText()).toBe("int z;\n");
    expect(reviewHost?.hidden).toBe(true);
    changesTab()?.click();
    expect(changeRow("02.cpp")?.getAttribute("aria-selected")).toBe("true");

    reviewHost
      ?.querySelector<HTMLButtonElement>('[data-path="01.cpp"] .hilo-judge-file-open')
      ?.click();
    await settle();
    expect(changesTab()?.getAttribute("aria-selected")).toBe("false");
    expect(reviewHost?.hidden).toBe(true);
    expect(editor.getDocumentText()).toBe("int a;\n");
    expect(editor.getEditorView()).toBe(instance);
    expect(instance.dom.parentElement).toBe(parent);
    expect(editor.getStoreSnapshot().mountCount).toBe(1);
    cockpit.destroy();
    editor.destroy();
    root.remove();
  });
});

it("tracks overlapping AST anchors across eight pending chats and clears closed warnings", () => {
  const change = (id: number, anchor: string) =>
    review({
      reviewId: String(id),
      chatId: `chat-${id}`,
      symbolAnchors: { "src/money.ts": [anchor] },
    });
  const panel = new JudgeReviewPanel(
    document,
    change(1, "sub"),
    actions(async () => {
      throw new Error("unexpected acceptance");
    }),
  );
  for (let id = 2; id <= 7; id++) panel.addReview(change(id, `unique${id}`));
  expect(panel.element.textContent).not.toContain("AST conflict");
  panel.addReview(change(8, "sub"));
  expect(panel.fileElement("src/money.ts")?.textContent).toContain(
    "AST conflict with chat-8 (sub)",
  );
  panel.addReview(change(8, ""));
  expect(panel.element.textContent).toContain("Possible file overlap");
  panel.removeReview("8");
  expect(panel.element.textContent).not.toContain("Possible file overlap");
});
