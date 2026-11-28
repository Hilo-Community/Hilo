/**
 * Paces how much of a streaming answer is shown, so text flows at a steady speed.
 *
 * Agents send text in uneven parts: Claude, measured, sends about 12 characters every 50 ms and,
 * every few hundred milliseconds, a pause followed by five parts at once. Drawn as they come, the
 * text stands still for three frames and then jumps a line. Here each frame shows a few more
 * characters at the speed the text has been arriving, and catches up when it falls behind, so
 * the reader sees a continuous flow that is never far behind what has arrived.
 */

/** How far the shown text may trail: the backlog is shown within about this time. */
const CATCH_UP_MS = 250;
/** Once the answer is complete, what is left is shown this fast. */
const FINISH_MS = 120;
/** How much recent arrival is averaged to know the speed of the text. */
const RATE_WINDOW_MS = 1000;
/** Never more than this behind: a huge part (a pasted file) is not typed out slowly. */
const MAX_BACKLOG = 600;

export class TextReveal {
  private arrivals: { at: number; chars: number }[] = [];
  private lastStep: number | undefined;
  private carry = 0;
  private finishing = false;

  constructor(
    /** Characters (UTF-16 code units, as JavaScript counts them) already on screen. */
    public shown: number,
    /** Characters received so far. */
    public target: number,
  ) {}

  /** More text arrived: the message is now `target` characters long. */
  push(target: number, now: number): void {
    const added = target - this.target;
    if (added <= 0) return;
    this.target = target;
    this.arrivals.push({ at: now, chars: added });
    while ((this.arrivals[0]?.at ?? now) < now - RATE_WINDOW_MS) this.arrivals.shift();
  }

  /** No more text will come: show the rest quickly. */
  finish(): void {
    this.finishing = true;
  }

  get done(): boolean {
    return this.shown >= this.target;
  }

  /** Advances one frame and returns how many characters to show now. */
  step(now: number): number {
    const elapsed = Math.min(100, Math.max(0, now - (this.lastStep ?? now - 16)));
    this.lastStep = now;
    const backlog = this.target - this.shown;
    if (backlog <= 0) return this.shown;
    if (backlog > MAX_BACKLOG) {
      this.shown = this.target - MAX_BACKLOG;
      return this.shown;
    }
    const first = this.arrivals[0];
    const received = this.arrivals.reduce((sum, arrival) => sum + arrival.chars, 0);
    // The speed text has been arriving at, over the recent window (never a burst's own speed).
    const rate = first ? received / Math.max(CATCH_UP_MS, now - first.at) : 0;
    const speed = Math.max(rate, backlog / (this.finishing ? FINISH_MS : CATCH_UP_MS));
    this.carry += speed * elapsed;
    const count = Math.max(1, Math.floor(this.carry));
    this.carry = Math.max(0, this.carry - count);
    this.shown = Math.min(this.target, this.shown + count);
    return this.shown;
  }
}
