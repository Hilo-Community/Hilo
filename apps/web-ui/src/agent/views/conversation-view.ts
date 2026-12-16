import {
  IncrementalMarkdownCache,
  renderChatMessage,
  renderMarkdownContent,
} from "../../ui/stream-renderer.js";
import { UI_STRINGS, uiText } from "../../ui/ui-strings.js";
import type { AgentState, Thought } from "../store.js";
import { CardView, ToolCardView } from "../tools/tool-card-view.js";
import { displayToolKind } from "../tools/tool-presentation.js";
import {
  type ActivityEntry,
  WorkGroupView,
  activityEntries,
  workDuration,
} from "./activity-view.js";
import { ChangesView, type FileChange, fileChanges } from "./changes-view.js";
import { formatDuration } from "./duration.js";
import { reconcileElements } from "./reconcile-elements.js";
import { ResponseActionsView } from "./response-actions.js";
import { TextReveal } from "./text-reveal.js";

export type ButtonFactory = (label: string, click: () => void) => HTMLButtonElement;
type Actions = {
  openLocation: (path: string, line: number) => void;
  openReview?: (changes: readonly FileChange[]) => boolean;
  hasPendingReview?: (changes: readonly FileChange[]) => boolean;
  answer: (permissionId: string, choice: boolean | string) => void;
  /** Sends the last request again; offered under the latest finished answer. */
  retry?: () => void;
};

/** How long each playful word for "Thinking…" stays before the next. */
const WORD_EVERY_MS = 3000;
/** Seconds of quiet before the live line says how long it has been. */
const QUIET_AFTER_S = 3;
/** How long a thought that has just finished stays open before it folds. */
const THOUGHT_LINGER_MS = 1000;

/** One cache per panel, pruned on removal/reset. Streaming preserves disclosure DOM and focus. */
export class ConversationView {
  private readonly messages = new Map<
    string,
    { article: HTMLElement; message: AgentState["messages"][number]; streaming: boolean }
  >();
  private readonly tools = new Map<string, ToolCardView>();
  private readonly groups = new Map<string, WorkGroupView>();
  /** "Thinking…" or "Exploring…" under the latest step while a turn runs. */
  private live:
    | { element: HTMLElement; spoken: HTMLElement; label: HTMLElement; quiet: HTMLElement }
    | undefined;
  /** When the live line appeared this turn, where its playful words start, and its phase. */
  private liveSince: number | undefined;
  private liveSeed = 0;
  private exploring = false;
  /** When something last changed on screen, and the timer that counts the quiet since. */
  private quietSince = 0;
  private quietMark = "";
  private quietTimer: ReturnType<typeof setInterval> | undefined;
  /** The same card shown as under way, kept per card so its view is not redrawn every frame. */
  private readonly preparing = new WeakMap<
    AgentState["tools"][number],
    AgentState["tools"][number]
  >();
  private readonly changes = new Map<string, ChangesView>();
  /** The Copy / Retry row of each finished answer, by the id of the answer's first message. */
  private readonly responses = new Map<string, ResponseActionsView>();
  private note: HTMLElement | undefined;
  private turnTime: HTMLElement | undefined;
  private readonly thoughts = new Map<string, CardView>();
  /** A finished thought stays open a moment so its last words can be read, then folds. */
  private readonly lingering = new Map<string, ReturnType<typeof setTimeout>>();
  private readonly wasRunning = new Map<string, boolean>();
  /** Each thought's Markdown, kept so a growing thought re-reads only its last block. */
  private readonly thoughtText = new Map<
    string,
    { source: string; cache: IncrementalMarkdownCache }
  >();
  private readonly permissions = new Map<string, { view: CardView; reason: string }>();
  /** Answers still being typed out on screen, with the Markdown of the part shown. */
  private readonly reveals = new Map<
    string,
    { pace: TextReveal; cache: IncrementalMarkdownCache }
  >();
  private revealing = false;
  private disposed = false;
  constructor(
    private readonly frame:
      | ((callback: () => void) => void)
      | null = typeof requestAnimationFrame === "function"
      ? (callback) => requestAnimationFrame(callback)
      : null,
    private readonly now: () => number = () => performance.now(),
  ) {}

  refreshReviewActions(hasPendingReview: (changes: readonly FileChange[]) => boolean): void {
    for (const view of this.changes.values()) view.refreshReviewAction(hasPendingReview);
  }

  /** Draws a message: a streaming answer that grew is typed out over the next frames. */
  private drawMessage(
    article: HTMLElement,
    message: AgentState["messages"][number],
    previous: AgentState["messages"][number] | undefined,
    streaming: boolean,
  ): void {
    const reveal = this.reveals.get(message.id);
    const grew =
      previous !== undefined &&
      message.text.length > previous.text.length &&
      message.text.startsWith(previous.text);
    if (this.frame && streaming && message.role === "assistant" && (grew || reveal)) {
      if (reveal) reveal.pace.push(message.text.length, this.now());
      else if (previous) {
        const pace = new TextReveal(previous.text.length, previous.text.length);
        pace.push(message.text.length, this.now());
        this.reveals.set(message.id, { pace, cache: new IncrementalMarkdownCache() });
      }
      this.scheduleReveal();
      return;
    }
    if (reveal && message.text === previous?.text && !reveal.pace.done) {
      // The answer is complete but not all on screen yet: the rest is shown quickly.
      reveal.pace.finish();
      return;
    }
    this.reveals.delete(message.id);
    renderChatMessage(article, message.role, message.text, message.html, streaming);
  }
  private scheduleReveal(): void {
    if (this.revealing || this.disposed || !this.frame) return;
    this.revealing = true;
    this.frame(() => this.revealFrame());
  }
  private revealFrame(): void {
    this.revealing = false;
    if (this.disposed) return;
    const now = this.now();
    for (const [id, { pace, cache }] of this.reveals) {
      const entry = this.messages.get(id);
      if (!entry) {
        this.reveals.delete(id);
        continue;
      }
      const { article, message, streaming } = entry;
      const previousShown = pace.shown;
      let shown = pace.step(now);
      // Never split a character that takes two UTF-16 units (an emoji, for one).
      const unit = message.text.charCodeAt(shown - 1);
      if (shown < message.text.length && unit >= 0xd800 && unit <= 0xdbff) shown += 1;
      pace.shown = shown;
      if (shown >= message.text.length) {
        this.reveals.delete(id);
        renderChatMessage(article, message.role, message.text, message.html, streaming);
      } else if (shown !== previousShown) {
        const part = message.text.slice(0, shown);
        renderChatMessage(article, message.role, part, cache.update(part), true);
      }
    }
    if (this.reveals.size) this.scheduleReveal();
  }
  elements(
    doc: Document,
    state: AgentState,
    button: ButtonFactory,
    actions: Actions,
  ): HTMLElement[] {
    const content: HTMLElement[] = [];
    if (state.restored && state.timeline.length) {
      if (!this.note) {
        this.note = doc.createElement("p");
        this.note.className = "hilo-agent-restored-note";
        this.note.textContent = UI_STRINGS.agent.restoredNote;
      }
      content.push(this.note);
    }
    const messages = new Map(state.messages.map((message) => [message.id, message]));
    for (const id of this.messages.keys()) {
      if (!messages.has(id)) this.messages.delete(id);
    }
    const thoughts = new Map(state.thoughts.map((thought) => [thought.id, thought]));
    // ACP calls a tool "pending" both while its input is still being written and while it waits
    // for the user. Only a permission on screen means the user is asked; otherwise it is under way.
    const asking = state.permissions.length > 0;
    const tools = new Map(
      state.tools.map((tool) => [tool.id, asking ? tool : this.underWay(tool)] as const),
    );
    // Everything is drawn in the order it happened: text, then the tool it announced, then more.
    const density = doc.documentElement.dataset.toolDensity;
    const entries = activityEntries(
      state.timeline,
      tools,
      density === "compact" ? "all" : density ? "none" : "work",
    );
    const messageTimes = messageClock(entries, state.messages, thoughts);
    // The last tool waiting for an answer: its permission card is drawn right under it.
    let waiting: HTMLElement | null = null;
    // Tools of the turn in progress; a turn that edited files ends with a summary.
    let turn: AgentState["tools"] = [];
    const usedChanges = new Set<string>();
    // The agent's text of the turn being drawn: a finished turn ends with its actions row.
    let answer: { id: string; texts: string[] } | null = null;
    const usedResponses = new Set<string>();
    const closeAnswer = (latest: boolean): HTMLElement | undefined => {
      const current = answer;
      answer = null;
      if (!current) return undefined;
      usedResponses.add(current.id);
      let view = this.responses.get(current.id);
      if (!view) {
        view = new ResponseActionsView(doc);
        this.responses.set(current.id, view);
      }
      const element = view.update(
        current.texts.join("\n\n").trim(),
        latest ? actions.retry : undefined,
      );
      content.push(element);
      return element;
    };
    const endTurn = () => {
      const first = turn[0];
      const files = fileChanges(turn);
      turn = [];
      if (!first || !files.length) return;
      usedChanges.add(first.id);
      let view = this.changes.get(first.id);
      if (!view) {
        view = new ChangesView(doc);
        this.changes.set(first.id, view);
      }
      content.push(
        view.update(files, actions.openLocation, actions.openReview, actions.hasPendingReview),
      );
    };
    const toolElement = (tool: AgentState["tools"][number]) => {
      turn.push(tool);
      let view = this.tools.get(tool.id);
      if (!view) {
        view = new ToolCardView(doc);
        this.tools.set(tool.id, view);
      }
      const element = view.update(tool, actions.openLocation);
      element.removeAttribute("role");
      if (tool.status === "pending") waiting = element;
      return element;
    };
    for (const [index, ref] of entries.entries()) {
      if (ref.type === "message") {
        const message = messages.get(ref.id);
        if (!message) continue;
        if (message.role === "user") {
          closeAnswer(false);
          endTurn();
        } else if (message.text.trim()) {
          answer ??= { id: ref.id, texts: [] };
          answer.texts.push(message.text);
        }
        const cached = this.messages.get(ref.id);
        const article = cached?.article ?? doc.createElement("article");
        const streaming =
          state.busy && index === entries.length - 1 && message.role === "assistant";
        if (
          cached?.message.role !== message.role ||
          cached.message.text !== message.text ||
          cached.message.html !== message.html ||
          cached.streaming !== streaming
        ) {
          this.drawMessage(article, message, cached?.message, streaming);
          this.messages.set(ref.id, { article, message, streaming });
        }
        // A short line right before some work ("Now the Tauri side:") reads as that step's heading.
        const next = entries[index + 1];
        article.classList.toggle(
          "hilo-agent-step-note",
          message.role === "assistant" &&
            next?.type === "work" &&
            next.tools.length > 0 &&
            isStepNote(message.text),
        );
        markTime(article, messageTimes.get(ref.id));
        content.push(article);
      } else if (ref.type === "thought") {
        const thought = thoughts.get(ref.id);
        if (thought) content.push(markTime(this.thought(doc, thought), thought.startedAt));
      } else if (ref.type === "work") {
        const children = ref.items.flatMap((item) => {
          if (item.type === "tool") return [toolElement(item.tool)];
          const thought = thoughts.get(item.id);
          return thought ? [this.thought(doc, thought)] : [];
        });
        // Thinking alone, with no tool, stays a plain "Thought for 3s" row.
        if (!ref.tools.length) {
          for (const [index, item] of ref.items.entries()) {
            const child = children[index];
            const thought = item.type === "thought" ? thoughts.get(item.id) : undefined;
            if (child) content.push(markTime(child, thought?.startedAt));
          }
          continue;
        }
        let view = this.groups.get(ref.id);
        if (!view) {
          view = new WorkGroupView(doc);
          this.groups.set(ref.id, view);
        }
        const groupThoughts = ref.items.flatMap((item) => {
          const thought = item.type === "thought" ? thoughts.get(item.id) : undefined;
          return thought ? [thought] : [];
        });
        const active = state.busy && ref === entries.at(-1);
        const element = view.update(
          ref.tools,
          children,
          active,
          workDuration(ref.tools, groupThoughts),
        );
        if (ref.tools.some((tool) => tool.status === "pending")) waiting = element;
        // The group's time is when its first step began.
        const began = [...ref.tools, ...groupThoughts]
          .map((step) => step.startedAt)
          .filter((at): at is number => typeof at === "number" && at > 0);
        content.push(markTime(element, began.length ? Math.min(...began) : undefined));
      } else {
        const tool = tools.get(ref.id);
        if (!tool) continue;
        content.push(markTime(toolElement(tool), tool.startedAt));
      }
    }
    let actionsRow: HTMLElement | undefined;
    if (!state.busy) {
      actionsRow = closeAnswer(true);
      endTurn();
    } else answer = null;
    for (const [key, view] of this.responses)
      if (!usedResponses.has(key)) {
        view.dispose();
        this.responses.delete(key);
      }
    for (const key of this.changes.keys()) if (!usedChanges.has(key)) this.changes.delete(key);
    if (state.plan.length) content.push(planList(doc, state.plan));
    // Anything new (a word, a tool, a step of a tool) restarts the quiet count.
    const mark = [
      state.timeline.length,
      state.messages.at(-1)?.text.length,
      state.thoughts.at(-1)?.text.length,
      state.tools.length,
      state.tools.at(-1)?.status,
      state.tools.at(-1)?.output?.length,
    ].join(":");
    if (mark !== this.quietMark) {
      this.quietMark = mark;
      this.quietSince = this.now();
    }
    if (state.busy && !state.permissions.length) {
      const active = turn.some(
        (tool) => displayToolKind(tool) !== "think" && tool.status === "running",
      );
      content.push(this.liveLine(doc, active));
    } else this.stopQuiet();
    // How long the turn took, once it is over: where the time went is worth knowing.
    const timing = state.turn;
    if (timing?.endedAt !== undefined && !state.busy && state.timeline.length) {
      this.turnTime ??= doc.createElement("p");
      this.turnTime.className = "hilo-agent-turn-time";
      const waiting = timing.waitingMs >= 1000 ? formatDuration(timing.waitingMs) : undefined;
      this.turnTime.textContent = uiText.workedFor(
        formatDuration(timing.endedAt - timing.startedAt),
        waiting,
      );
      // Beside the latest answer's actions, as one quiet footer; on its own otherwise.
      if (actionsRow) actionsRow.append(this.turnTime);
      else content.push(this.turnTime);
    }
    const groupIds = new Set(entries.filter((ref) => ref.type === "work").map((ref) => ref.id));
    for (const key of this.groups.keys()) if (!groupIds.has(key)) this.groups.delete(key);
    for (const key of this.tools.keys())
      if (!state.tools.some((tool) => tool.id === key)) this.tools.delete(key);
    for (const key of this.thoughts.keys())
      if (!state.thoughts.some((thought) => thought.id === key)) {
        this.thoughts.delete(key);
        this.thoughtText.delete(key);
        this.wasRunning.delete(key);
        clearTimeout(this.lingering.get(key));
        this.lingering.delete(key);
      }
    for (const key of this.permissions.keys()) {
      if (!state.permissions.some((permission) => permission.id === key))
        this.permissions.delete(key);
    }
    for (const permission of state.permissions) {
      let cached = this.permissions.get(permission.id);
      if (!cached || cached.reason !== permission.reason) {
        const view = new CardView(doc);
        view.element.classList.add("hilo-agent-permission");
        const reason = doc.createElement("p");
        reason.className = "hilo-agent-card-note";
        reason.textContent = permission.reason;
        const choices = doc.createElement("div");
        choices.className = "hilo-agent-permission-actions";
        const options: unknown[] = Array.isArray(permission.options) ? permission.options : [];
        for (const value of options) {
          if (typeof value !== "object" || value === null) continue;
          const { optionId, name, hostConfirmation } = value as Record<string, unknown>;
          if (
            typeof optionId !== "string" ||
            !optionId ||
            optionId.length > 256 ||
            typeof name !== "string" ||
            !name ||
            hostConfirmation === true
          )
            continue;
          choices.append(button(name, () => actions.answer(permission.id, optionId)));
        }
        if (!choices.childElementCount) {
          choices.append(
            button(UI_STRINGS.agent.allow, () => actions.answer(permission.id, true)),
            button(UI_STRINGS.agent.reject, () => actions.answer(permission.id, false)),
          );
        }
        view.body.append(reason, choices);
        view.update("permission", "pending", UI_STRINGS.agent.waitingPermission, "", true, true);
        cached = { view, reason: permission.reason };
        this.permissions.set(permission.id, cached);
      }
      const at = waiting ? content.indexOf(waiting) : -1;
      cached.view.element.toggleAttribute("data-attached", at >= 0);
      if (at >= 0) content.splice(at + 1, 0, cached.view.element);
      else content.push(cached.view.element);
      // A second permission goes under the first one, not between the tool and its card.
      waiting = at >= 0 ? cached.view.element : null;
    }
    return content;
  }
  /**
   * Where the turn is now, under everything it has written: "Exploring…" while a tool of the
   * turn runs, otherwise "Thinking…" (before the first word, between tools, while text
   * streams). One element, so changing phase never moves the text above it.
   */
  private liveLine(doc: Document, exploring: boolean): HTMLElement {
    if (!this.live) {
      const element = doc.createElement("div");
      element.className = "hilo-agent-live";
      element.setAttribute("role", "status");
      // What a screen reader hears: the phase, which changes only when the phase does.
      const spoken = doc.createElement("span");
      spoken.className = "hilo-sr-only";
      // What is seen: the phase, or a playful word for it that changes every few seconds.
      const label = doc.createElement("span");
      label.className = "hilo-agent-live-label";
      label.setAttribute("aria-hidden", "true");
      // The seconds change every second: shown, but not read out each time.
      const quiet = doc.createElement("span");
      quiet.className = "hilo-agent-live-time";
      quiet.setAttribute("aria-hidden", "true");
      element.append(spoken, label, quiet);
      this.live = { element, spoken, label, quiet };
    }
    if (this.liveSince === undefined) {
      this.liveSince = this.now();
      this.liveSeed = Math.floor(Math.random() * UI_STRINGS.agent.thinkingWords.length);
    }
    this.exploring = exploring;
    const phase = this.exploring ? UI_STRINGS.agent.exploring : UI_STRINGS.agent.thinking;
    if (this.live.spoken.textContent !== phase) this.live.spoken.textContent = phase;
    this.live.element.dataset.phase = this.exploring ? "exploring" : "thinking";
    this.refreshLive();
    this.quietTimer ??= setInterval(() => this.refreshLive(), 1000);
    return this.live.element;
  }
  private underWay(tool: AgentState["tools"][number]): AgentState["tools"][number] {
    if (tool.status !== "pending") return tool;
    let shown = this.preparing.get(tool);
    if (!shown) {
      shown = { ...tool, status: "running" };
      this.preparing.set(tool, shown);
    }
    return shown;
  }
  /**
   * Thinking first reads "Thinking…", then a playful word for it ("Philosophizing…",
   * "Gambling…") that changes every few seconds; exploring always reads "Exploring…". After a
   * few seconds with nothing new, how long the agent has been quiet.
   */
  private refreshLive(): void {
    if (!this.live) return;
    const words = UI_STRINGS.agent.thinkingWords;
    const shown = this.now() - (this.liveSince ?? this.now());
    const word = this.exploring
      ? UI_STRINGS.agent.exploring
      : shown < WORD_EVERY_MS
        ? UI_STRINGS.agent.thinking
        : (words[(this.liveSeed + Math.floor(shown / WORD_EVERY_MS) - 1) % words.length] ??
          UI_STRINGS.agent.thinking);
    if (this.live.label.textContent !== word) this.live.label.textContent = word;
    const seconds = Math.floor((this.now() - this.quietSince) / 1000);
    const text = seconds >= QUIET_AFTER_S ? `${seconds}s` : "";
    if (this.live.quiet.textContent !== text) this.live.quiet.textContent = text;
  }
  private stopQuiet(): void {
    if (this.quietTimer !== undefined) clearInterval(this.quietTimer);
    this.quietTimer = undefined;
    this.liveSince = undefined;
  }
  private thought(doc: Document, thought: Thought): HTMLElement {
    let view = this.thoughts.get(thought.id);
    if (!view) {
      view = new CardView(doc);
      view.element.classList.add("hilo-agent-activity", "hilo-agent-thinking");
      this.thoughts.set(thought.id, view);
    }
    // A thought is written in Markdown (`**Plan the check**`), and starts with blank lines.
    const source = thought.text.trim();
    const kept = this.thoughtText.get(thought.id) ?? {
      source: "",
      cache: new IncrementalMarkdownCache(),
    };
    this.thoughtText.set(thought.id, kept);
    if (
      kept.source !== source ||
      !view.body.firstChild ||
      this.wasRunning.get(thought.id) !== thought.running
    ) {
      kept.source = source;
      renderMarkdownContent(view.body, source, kept.cache.update(source), thought.running);
    }
    const label = thought.running
      ? UI_STRINGS.agent.thinking
      : thought.durationMs === undefined
        ? UI_STRINGS.agent.thought
        : thought.durationMs < 1000
          ? UI_STRINGS.agent.thoughtBriefly
          : uiText.thoughtDuration(Math.round(thought.durationMs / 1000));
    const apply = (open: boolean) =>
      view.update(
        "think",
        thought.running ? "running" : "done",
        label,
        "",
        source.length > 0,
        open,
      );
    // The reader chose by clicking, or the panel chooses: open while it thinks, fold a moment
    // after it stops. A click always wins (the card remembers it).
    if (this.wasRunning.get(thought.id) && !thought.running && !this.lingering.has(thought.id)) {
      this.lingering.set(
        thought.id,
        setTimeout(() => {
          this.lingering.delete(thought.id);
          apply(false);
        }, THOUGHT_LINGER_MS),
      );
    }
    this.wasRunning.set(thought.id, thought.running);
    apply(thought.running || this.lingering.has(thought.id));
    return view.element;
  }
  /** Stops the timers that fold finished thoughts. */
  dispose(): void {
    this.disposed = true;
    this.stopQuiet();
    this.reveals.clear();
    for (const view of this.responses.values()) view.dispose();
    for (const timer of this.lingering.values()) clearTimeout(timer);
    this.lingering.clear();
  }
  render(
    root: HTMLElement,
    state: AgentState,
    button: ButtonFactory,
    actions: Actions,
  ): HTMLElement | undefined {
    root.toggleAttribute("data-busy", state.busy);
    const scroller = root.parentElement;
    const topBefore = scroller ? scroller.scrollTop : 0;
    const children = this.elements(root.ownerDocument, state, button, actions);
    reconcileElements(root, children);
    if (scroller && scroller.scrollTop < topBefore) root.dataset.clamped = "true";
    for (let index = children.length - 1; index >= 0; index--) {
      const child = children[index];
      if (child?.dataset.role === "user") return child;
    }
    return undefined;
  }
}

const CLOCK = new Intl.DateTimeFormat(undefined, { hour: "2-digit", minute: "2-digit" });
/**
 * The time a block began, shown in the margin on its left while the pointer is over it
 * (`data-time`, drawn by CSS). Moments before 2001 are a clock that was not set: none is shown.
 */
function markTime(element: HTMLElement, at: number | undefined): HTMLElement {
  const text = at !== undefined && at > 978_307_200_000 ? CLOCK.format(at) : "";
  if (text) {
    if (element.dataset.time !== text) element.dataset.time = text;
  } else if (element.dataset.time !== undefined) delete element.dataset.time;
  return element;
}

/**
 * When each message began. A message saved before messages kept their time has none: the
 * agent's text gets the moment the step before it ended (it follows what came before it), the
 * reader's message the moment the work after it began (sending is what starts it); each falls
 * back to the other side when there is nothing on its own.
 */
function messageClock(
  entries: readonly ActivityEntry[],
  messages: AgentState["messages"],
  thoughts: ReadonlyMap<string, Thought>,
): Map<string, number> {
  const byId = new Map(messages.map((message) => [message.id, message]));
  const known = (at: number | undefined) => (at !== undefined && at > 0 ? at : undefined);
  // When each entry began and ended, where it is known.
  const spans = entries.map((ref) => {
    if (ref.type === "message") {
      const at = known(byId.get(ref.id)?.at);
      return { start: at, end: at };
    }
    if (ref.type === "thought") {
      const thought = thoughts.get(ref.id);
      const start = known(thought?.startedAt);
      return { start, end: start === undefined ? undefined : start + (thought?.durationMs ?? 0) };
    }
    const steps =
      ref.type === "work"
        ? [
            ...ref.tools,
            ...ref.items.flatMap((item) => {
              const thought = item.type === "thought" ? thoughts.get(item.id) : undefined;
              return thought ? [thought] : [];
            }),
          ]
        : [];
    const starts = steps.flatMap((step) => known(step.startedAt) ?? []);
    const ends = steps.flatMap((step) => {
      const start = known(step.startedAt);
      return start === undefined ? [] : [start + (step.durationMs ?? 0)];
    });
    return {
      start: starts.length ? Math.min(...starts) : undefined,
      end: ends.length ? Math.max(...ends) : undefined,
    };
  });
  const times = new Map<string, number>();
  let before: number | undefined;
  for (const [index, ref] of entries.entries()) {
    const span = spans[index];
    if (ref.type === "message") {
      const after = spans.slice(index + 1).find((next) => next.start)?.start;
      // The reader's message starts the work after it; the agent's text follows what it did.
      const at =
        span?.start ?? (byId.get(ref.id)?.role === "user" ? (after ?? before) : (before ?? after));
      if (at !== undefined) times.set(ref.id, at);
    }
    before = span?.end ?? span?.start ?? before;
  }
  return times;
}

/** One short sentence or two, without paragraphs, lists, tables or code. */
function isStepNote(text: string): boolean {
  const line = text.trim();
  return line.length > 0 && line.length <= 240 && !/\n\s*\n|^\s*([-*|>#]|\d+\.)\s|```/m.test(line);
}

/** Stateless rendering for isolated previews; mounted panels own a ConversationView. */
export function conversationElements(
  doc: Document,
  state: AgentState,
  button: ButtonFactory,
  actions: Actions,
): HTMLElement[] {
  return new ConversationView().elements(doc, state, button, actions);
}

export function planList(doc: Document, plan: AgentState["plan"]): HTMLElement {
  const list = doc.createElement("ol");
  list.className = "hilo-agent-plan";
  list.setAttribute("aria-label", UI_STRINGS.agent.plan);
  for (const entry of plan) {
    const item = doc.createElement("li");
    const status =
      entry.status === "completed" || entry.status === "in_progress" ? entry.status : "pending";
    item.dataset.status = status;
    if (status === "in_progress") item.setAttribute("aria-current", "step");
    const mark = doc.createElement("span");
    mark.className = "hilo-agent-plan-mark";
    mark.setAttribute("aria-hidden", "true");
    mark.textContent = status === "completed" ? "✓" : status === "in_progress" ? "◐" : "○";
    const text = doc.createElement("span");
    text.textContent = entry.content;
    const state = doc.createElement("span");
    state.className = "hilo-agent-plan-state";
    state.textContent = UI_STRINGS.agent.planStates[status];
    item.append(mark, text, state);
    list.append(item);
  }
  return list;
}
