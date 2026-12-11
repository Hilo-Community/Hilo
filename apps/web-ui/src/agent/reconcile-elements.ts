/** Reuse existing nodes so streaming does not reset disclosure focus or scroll. */
export function reconcileElements(root: HTMLElement, children: HTMLElement[]): void {
  const wanted = new Set(children);
  for (const child of Array.from(root.children)) {
    if (!wanted.has(child as HTMLElement)) child.remove();
  }
  let next = root.firstChild;
  for (const child of children) {
    if (child === next) next = next.nextSibling;
    else root.insertBefore(child, next);
  }
  while (next) {
    const following = next.nextSibling;
    root.removeChild(next);
    next = following;
  }
}
