/** Readers for untrusted adapter JSON: they never trust its shape. */
export function field(value: unknown, key: string): unknown {
  return typeof value === "object" && value !== null
    ? (value as Record<string, unknown>)[key]
    : undefined;
}
export function list(value: unknown): unknown[] {
  return Array.isArray(value) ? value : [];
}
export function int(value: unknown): number | null {
  return typeof value === "number" && Number.isInteger(value) ? value : null;
}
export function text(value: unknown, fallback = ""): string {
  return typeof value === "string" || typeof value === "number" ? String(value) : fallback;
}
