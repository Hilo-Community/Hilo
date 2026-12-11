/** Independent deadlines so replacing one message never dismisses another. */
export class NoticeTimers<Key = HTMLElement> {
  private readonly timers = new Map<Key, ReturnType<typeof setTimeout>>();

  schedule(key: Key, dismiss: () => void): void {
    this.cancel(key);
    this.timers.set(
      key,
      setTimeout(() => {
        this.timers.delete(key);
        dismiss();
      }, 5000),
    );
  }

  cancel(key: Key): void {
    clearTimeout(this.timers.get(key));
    this.timers.delete(key);
  }

  clear(): void {
    for (const timer of this.timers.values()) clearTimeout(timer);
    this.timers.clear();
  }
}

export class PanelNotices extends NoticeTimers<HTMLElement> {
  show(element: HTMLElement, text: string | null, pending = false): void {
    this.cancel(element);
    element.textContent = text;
    if (text && !pending)
      this.schedule(element, () => {
        element.textContent = "";
      });
  }
}
