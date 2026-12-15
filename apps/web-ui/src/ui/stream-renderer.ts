import type { CockpitChatMessage, Zone3MultiChatState } from "../stores/index.js";
import type { AtomicStore } from "../stores/index.js";
import { enhanceCodeBlocks } from "./code-blocks.js";
import { renderMarkdownBlock } from "./markdown.js";

/** Use sanitized Markdown blocks when available, and otherwise display the raw text. */
export function renderChatMessage(
  article: HTMLElement,
  role: string,
  text: string,
  html: readonly string[],
  streaming = false,
): void {
  article.dataset.role = role;
  article.setAttribute("aria-label", role);
  article.classList.add("hilo-markdown", "prose", "max-w-none");
  renderMarkdownContent(article, text, html, streaming);
}

/** Shared streaming DOM/height handling for answers and reasoning cards. */
export function renderMarkdownContent(
  article: HTMLElement,
  text: string,
  html: readonly string[],
  streaming = false,
): void {
  // Markdown can become shorter as an unfinished paragraph turns into a list/table/fence.
  // Reserve the visible height before replacing its DOM so the browser cannot clamp the
  // transcript upwards mid-stream. Release the reserve only after the final DOM is installed.
  if (streaming) {
    const height = article.getBoundingClientRect().height;
    if (height > 0) article.style.minHeight = `${height}px`;
  }
  if (html.length) {
    patchBlocks(article, html);
    const tail = streaming ? drawnBlocks.get(article)?.nodes.at(-1) : undefined;
    enhanceCodeBlocks(article, tail);
  } else {
    drawnBlocks.delete(article);
    if (article.textContent !== text) article.textContent = text;
  }
  if (!streaming) article.style.removeProperty("min-height");
}

/** The Markdown blocks a message shows, and the DOM nodes each one became. */
interface DrawnBlocks {
  sources: string[];
  nodes: Node[][];
}
const drawnBlocks = new WeakMap<HTMLElement, DrawnBlocks>();

/**
 * Replaces only the blocks whose HTML changed. Rewriting the whole message on every streamed
 * frame destroyed the reader's selection (and the nodes it was anchored in) even in paragraphs
 * that had long stopped changing; now a selection in a finished block survives the stream.
 */
function patchBlocks(article: HTMLElement, html: readonly string[]): void {
  // Same text as `html.join("\n")`: the line break before each block is part of that block.
  const sources = html.map((block, index) => (index ? `\n${block}` : block));
  let drawn = drawnBlocks.get(article);
  const tracked = drawn?.nodes.reduce((sum, nodes) => sum + nodes.length, 0) ?? 0;
  // Something else wrote into the article (or nothing was drawn yet): start over.
  if (
    !drawn ||
    tracked !== article.childNodes.length ||
    drawn.nodes.some((nodes) => nodes.some((node) => node.parentNode !== article))
  ) {
    article.replaceChildren();
    drawn = { sources: [], nodes: [] };
    drawnBlocks.set(article, drawn);
  }
  for (let index = sources.length; index < drawn.nodes.length; index += 1) {
    for (const node of drawn.nodes[index] ?? []) article.removeChild(node);
  }
  drawn.sources.length = Math.min(drawn.sources.length, sources.length);
  drawn.nodes.length = Math.min(drawn.nodes.length, sources.length);
  const doc = article.ownerDocument;
  for (const [index, source] of sources.entries()) {
    if (drawn.sources[index] === source) continue;
    const template = doc.createElement("template");
    template.innerHTML = source;
    const fresh = Array.from(template.content.childNodes);
    const old = drawn.nodes[index] ?? [];
    if (growCodeBlock(old, fresh)) {
      drawn.sources[index] = source;
      continue;
    }
    const before = old[0] ?? drawn.nodes.slice(index + 1).find((nodes) => nodes.length)?.[0];
    if (before) for (const node of fresh) article.insertBefore(node, before);
    else article.append(...fresh);
    for (const node of old) article.removeChild(node);
    drawn.sources[index] = source;
    drawn.nodes[index] = fresh;
  }
}

/** Keeps the code card, horizontal scroll and selection while a standalone fence grows. */
function growCodeBlock(old: Node[], fresh: Node[]): boolean {
  const oldCard = old.at(-1);
  const newCard = fresh.at(-1);
  if (
    old.length !== fresh.length ||
    old.length > 2 ||
    !(oldCard instanceof Element && oldCard.matches(".hilo-code")) ||
    !(newCard instanceof Element && newCard.matches(".hilo-code")) ||
    (old.length === 2 && !old[0]?.isEqualNode(fresh[0] ?? null))
  )
    return false;

  const oldCode = oldCard.querySelector("pre[data-lang] > code");
  const newCode = newCard.querySelector("pre[data-lang] > code");
  const text = oldCode?.firstChild;
  const next = newCode?.textContent;
  if (
    !oldCode ||
    !newCode ||
    oldCode.parentElement?.getAttribute("data-lang") !==
      newCode.parentElement?.getAttribute("data-lang") ||
    next == null ||
    (text && (!(text instanceof Text) || text !== oldCode.lastChild))
  )
    return false;

  if (!text) {
    oldCode.textContent = next;
  } else if (next.startsWith(text.data)) {
    text.appendData(next.slice(text.length));
  } else if (
    text.data.startsWith(next) &&
    /^[ \t]*(?:`{1,2}|~{1,2})$/.test(text.data.slice(next.length))
  ) {
    // The partial closing fence was displayed as code until its last marker arrived.
    text.deleteData(next.length, text.length - next.length);
  } else {
    return false;
  }
  return true;
}

const renderMarkdownBlockToHtml = renderMarkdownBlock;

/**
 * Incremental block-level Markdown parser caching finalized paragraphs and closed code fences
 * so streaming long messages never re-parses already stabilized blocks (`LOT-005` §4.8).
 */
export class IncrementalMarkdownCache {
  private readonly finalizedRawBlocks: string[] = [];
  private readonly finalizedHtmlBlocks: string[] = [];
  private parseCalls = 0;

  update(fullMarkdown: string): readonly string[] {
    const rawBlocks = this.splitStableAndTailBlocks(fullMarkdown);
    const stableCount = Math.max(0, rawBlocks.length - 1);

    for (let i = 0; i < stableCount; i += 1) {
      const raw = rawBlocks[i] ?? "";
      if (this.finalizedRawBlocks[i] !== raw) {
        this.finalizedRawBlocks[i] = raw;
        this.finalizedHtmlBlocks[i] = renderMarkdownBlockToHtml(raw);
        this.parseCalls += 1;
      }
    }
    this.finalizedRawBlocks.length = stableCount;
    this.finalizedHtmlBlocks.length = stableCount;

    if (rawBlocks.length === 0) {
      return [];
    }
    const tailBlock = rawBlocks[rawBlocks.length - 1] ?? "";
    this.parseCalls += 1;
    const tailHtml = renderMarkdownBlockToHtml(tailBlock);
    return [...this.finalizedHtmlBlocks, tailHtml];
  }

  getParseCallCount(): number {
    return this.parseCalls;
  }

  getCachedStableBlockCount(): number {
    return this.finalizedHtmlBlocks.length;
  }

  private splitStableAndTailBlocks(markdown: string): string[] {
    if (markdown.length === 0) {
      return [];
    }
    const blocks: string[] = [];
    let current = "";
    let insideFence = false;
    const lines = markdown.split("\n");

    for (let i = 0; i < lines.length; i += 1) {
      const line = lines[i] ?? "";
      if (line.trimStart().startsWith("```")) {
        insideFence = !insideFence;
      }
      if (!insideFence && line.trim() === "" && current.trim().length > 0) {
        blocks.push(current);
        current = "";
      } else {
        current = current.length === 0 ? line : `${current}\n${line}`;
      }
    }
    if (current.length > 0) {
      blocks.push(current);
    }
    return blocks;
  }
}

export type FrameScheduler = (callback: () => void) => void;

function defaultFrameScheduler(callback: () => void): void {
  if (typeof requestAnimationFrame === "function") {
    requestAnimationFrame(() => callback());
  } else {
    setTimeout(callback, 16);
  }
}

interface PendingChatStreamBuffer {
  readonly chatId: string;
  readonly messageId: string;
  appendedTokens: string;
  completed: boolean;
}

/**
 * Coalesces incoming AI stream tokens (e.g. 150 tokens/s) and continuous terminal log lines
 * into `16 ms` (`requestAnimationFrame`) batches on `Zone3MultiChatStore`, preventing WebView main-thread saturation
 * and guaranteeing `0` re-renders on `Zone2` (file tree) and `Zone4` (CodeMirror 6 inspector).
 */
export class FrameBatchedStreamRenderer {
  private readonly zone3Store: AtomicStore<Zone3MultiChatState>;
  private readonly scheduleFrame: FrameScheduler;
  private readonly pendingTokenBuffers = new Map<string, PendingChatStreamBuffer>();
  private readonly pendingTerminalLogs = new Map<string, string[]>();
  private readonly markdownCaches = new Map<string, IncrementalMarkdownCache>();
  private frameScheduled = false;
  private flushCount = 0;
  private totalIngestedTokens = 0;
  private totalIngestedLogLines = 0;

  constructor(
    zone3Store: AtomicStore<Zone3MultiChatState>,
    scheduleFrame: FrameScheduler = defaultFrameScheduler,
  ) {
    this.zone3Store = zone3Store;
    this.scheduleFrame = scheduleFrame;
  }

  /**
   * Queue an incoming AI token chunk for `(chatId, messageId)` without mutating the store until the next 16 ms frame.
   */
  enqueueToken(chatId: string, messageId: string, tokenChunk: string, completed = false): void {
    const key = `${chatId}::${messageId}`;
    const existing = this.pendingTokenBuffers.get(key);
    if (existing) {
      existing.appendedTokens += tokenChunk;
      existing.completed = existing.completed || completed;
    } else {
      this.pendingTokenBuffers.set(key, {
        chatId,
        messageId,
        appendedTokens: tokenChunk,
        completed,
      });
    }
    this.totalIngestedTokens += 1;
    this.ensureFrameScheduled();
  }

  /**
   * Queue a terminal log line for `chatId` to be flushed in the same 16 ms frame tick.
   */
  enqueueTerminalLog(chatId: string, logLine: string): void {
    const list = this.pendingTerminalLogs.get(chatId);
    if (list) {
      list.push(logLine);
    } else {
      this.pendingTerminalLogs.set(chatId, [logLine]);
    }
    this.totalIngestedLogLines += 1;
    this.ensureFrameScheduled();
  }

  /**
   * Synchronously flush all buffered tokens and terminal logs in a single atomic store update.
   */
  flushNow(): void {
    this.frameScheduled = false;
    if (this.pendingTokenBuffers.size === 0 && this.pendingTerminalLogs.size === 0) {
      return;
    }

    const tokenEntries = Array.from(this.pendingTokenBuffers.values());
    const logEntries = Array.from(this.pendingTerminalLogs.entries());
    this.pendingTokenBuffers.clear();
    this.pendingTerminalLogs.clear();
    this.flushCount += 1;

    this.zone3Store.setState((prev) => {
      const nextMessagesByChat: Record<string, readonly CockpitChatMessage[]> = {
        ...prev.messagesByChatId,
      };
      const nextLogsByChat: Record<string, readonly string[]> = {
        ...prev.terminalLogsByChatId,
      };

      for (const entry of tokenEntries) {
        const currentList = [...(nextMessagesByChat[entry.chatId] ?? [])];
        const msgKey = `${entry.chatId}::${entry.messageId}`;
        let mdCache = this.markdownCaches.get(msgKey);
        if (!mdCache) {
          mdCache = new IncrementalMarkdownCache();
          this.markdownCaches.set(msgKey, mdCache);
        }

        const idx = currentList.findIndex((m) => m.messageId === entry.messageId);
        const existingMsg = idx >= 0 ? currentList[idx] : undefined;
        if (existingMsg) {
          const updatedContent = existingMsg.content + entry.appendedTokens;
          const renderedHtmlBlocks = mdCache.update(updatedContent);
          currentList[idx] = {
            ...existingMsg,
            content: updatedContent,
            renderedHtmlBlocks,
            streaming: !entry.completed,
          };
        } else {
          const renderedHtmlBlocks = mdCache.update(entry.appendedTokens);
          currentList.push({
            messageId: entry.messageId,
            chatId: entry.chatId,
            role: "assistant",
            content: entry.appendedTokens,
            renderedHtmlBlocks,
            streaming: !entry.completed,
          });
        }
        nextMessagesByChat[entry.chatId] = currentList;
      }

      for (const [chatId, lines] of logEntries) {
        const existingLogs = nextLogsByChat[chatId] ?? [];
        nextLogsByChat[chatId] = [...existingLogs, ...lines];
      }

      return {
        ...prev,
        messagesByChatId: nextMessagesByChat,
        terminalLogsByChatId: nextLogsByChat,
      };
    });
  }

  getStats(): {
    readonly flushCount: number;
    readonly totalIngestedTokens: number;
    readonly totalIngestedLogLines: number;
  } {
    return {
      flushCount: this.flushCount,
      totalIngestedTokens: this.totalIngestedTokens,
      totalIngestedLogLines: this.totalIngestedLogLines,
    };
  }

  getMarkdownCache(chatId: string, messageId: string): IncrementalMarkdownCache | undefined {
    return this.markdownCaches.get(`${chatId}::${messageId}`);
  }

  private ensureFrameScheduled(): void {
    if (this.frameScheduled) {
      return;
    }
    this.frameScheduled = true;
    this.scheduleFrame(() => {
      if (this.frameScheduled) {
        this.flushNow();
      }
    });
  }
}
