/**
 * ADR0460 (M12-T02): formats terminal snippets for one-click insertion into the active AI terminal
 * or notepad. Pure formatting; never sends Enter. ADR0465 removed the editor/Diff selection sender.
 */
export const AI_CONTEXT_SNIPPET_MAX_CHARS = 4000;

export function formatTerminalContext(text: string): string {
  const normalized = text.replace(/\r\n?/g, "\n").trim();
  if (!normalized) return "";
  const truncated = normalized.length > AI_CONTEXT_SNIPPET_MAX_CHARS;
  const snippet = truncated ? `${normalized.slice(0, AI_CONTEXT_SNIPPET_MAX_CHARS)}\n…` : normalized;
  const fence = snippet.includes("```") ? "````" : "```";
  return `${fence}text\n${snippet}\n${fence}\n`;
}
