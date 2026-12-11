/** ACP adapters can derive a title from a Hilo context block instead of the user prompt. */
export function isAcpContextTitle(title: string): boolean {
  const text = title.trimStart();
  return (
    text.startsWith("About the environment you run in (from the editor, not a request):") ||
    text.startsWith("Earlier conversation for reference (quoted history, not a new request):")
  );
}
