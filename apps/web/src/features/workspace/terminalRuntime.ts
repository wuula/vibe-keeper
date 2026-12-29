import { toolLabel } from "../../components/ui";
import type { ToolKind } from "../../lib/model";
import { terminalKey, type EmbeddedTerminal, type TerminalSummary, type UuidTarget } from "./api";

/** A historical compatibility link never proves the current shell-first foreground session. */
export function currentTerminalSessionId(entry: EmbeddedTerminal | undefined): string | undefined {
  if (!entry || entry.terminal.state !== "running") return undefined;
  if (entry.integration && entry.integration.route !== "legacy") return undefined;
  return (entry.shell_first ? entry.active_session_id : entry.linked_session_id) || undefined;
}

/** ADR0566: Codex-only evidence is out of date once another AI tool holds the foreground. */
const codexReplaced = (entry: EmbeddedTerminal) => !!entry.foreground_tool && entry.foreground_tool !== "codex";

/** This is an observation of a submitted prompt, never an exact-current binding. */
export function recentTerminalSessionId(entry: EmbeddedTerminal | undefined): string | undefined {
  const integration = entry?.integration;
  if (entry?.terminal.state !== "running" || integration?.route !== "codex_post_prompt_v1"
    || !integration.capabilities.recent_observation || codexReplaced(entry)) return undefined;
  return integration.recent?.runtime_generation === integration.runtime_generation ? integration.recent.session_id : undefined;
}

export function terminalUuidTarget(entry: EmbeddedTerminal | undefined, id: string | undefined): UuidTarget | undefined {
  const integration = entry?.integration;
  if (!entry || !id || integration?.route !== "codex_post_prompt_v1"
    || !integration.origins?.some(origin => origin.session_id === id && origin.runtime_generation === integration.runtime_generation)) return undefined;
  return { session_id: id, terminal_id: entry.terminal.terminal_id, host_generation: entry.terminal.host_generation, runtime_generation: integration.runtime_generation };
}

export function observedTerminalSessionId(entry: EmbeddedTerminal | undefined): string | undefined {
  return recentTerminalSessionId(entry) ?? currentTerminalSessionId(entry);
}

/**
 * ADR0365: catalog display only. Falls back to the Service's unique terminal-title Codex hint
 * (ADR0358) when no exact link exists; never use it to authorize stop/send/guard/close.
 */
export function displayTerminalSessionId(entry: EmbeddedTerminal | undefined): string | undefined {
  const observed = observedTerminalSessionId(entry);
  if (observed || !entry?.shell_first || entry.terminal.state !== "running" || codexReplaced(entry)) return observed;
  return entry.title_session_id || undefined;
}

/**
 * ADR0594: the built-in terminal to show for a session, for navigation only. Prefers the terminal
 * displaying it now, then the only running terminal that has held it; an ambiguous match is no match.
 */
export function terminalForSession(entries: readonly EmbeddedTerminal[], sessionId: string): EmbeddedTerminal | undefined {
  const shown = entries.filter(entry => displayTerminalSessionId(entry) === sessionId);
  if (shown.length) return shown.length === 1 ? shown[0] : undefined;
  const held = entries.filter(entry => entry.terminal.state === "running"
    && (terminalUuidTarget(entry, sessionId) || entry.active_session_id === sessionId || entry.linked_session_id === sessionId || entry.associated_session_ids?.includes(sessionId)));
  return held.length === 1 ? held[0] : undefined;
}

const SESSION_TOOLS: readonly ToolKind[] = ["codex", "claude", "antigravity", "pi"];

/** The tool encoded in a Service session id (`<tool>:<home digest>:<native id>`). */
export function sessionIdTool(id: string | undefined): ToolKind | undefined {
  const prefix = id?.split(":", 1)[0];
  return SESSION_TOOLS.find(tool => tool === prefix);
}

/**
 * Display-only tool: the shown session's tool, else Codex for a bare title hint (ADR0358 hints only
 * name Codex). ADR0464: an exact link whose summary is not listed yet still shows its id's tool.
 * ADR0566: without a session, the foreground tool wins over the tool the terminal was created with.
 */
export function displayTerminalTool(entry: EmbeddedTerminal, sessions: readonly { id: string; tool: ToolKind }[]): ToolKind | null | undefined {
  const id = displayTerminalSessionId(entry);
  return (id ? sessions.find(session => session.id === id)?.tool : undefined)
    ?? (id && id === entry.title_session_id ? "codex" : sessionIdTool(id) ?? entry.foreground_tool ?? entry.tool);
}

export function terminalSecondaryLine(terminal: TerminalSummary): string {
  return terminal.process_id ? `PID ${terminal.process_id}` : terminal.terminal_id.slice(0, 8);
}

/**
 * ADR0365: a default-named Shell currently showing an AI tool reads like a launched AI terminal,
 * using the Service's `<Tool> · <directory>` format. ADR0566: so does a default-named AI terminal
 * now showing another tool. Display only; the stored name is unchanged.
 */
export function displayTerminalName(entry: EmbeddedTerminal, tool: ToolKind | null | undefined): string {
  const directory = entry.terminal.working_directory.split(/[\\/]/).filter(Boolean).pop() ?? "";
  const defaultName = entry.tool ? `${toolLabel(entry.tool)} · ${directory}` : "Shell";
  if (!tool || tool === entry.tool || entry.terminal.display_name !== defaultName) return entry.terminal.display_name;
  return `${toolLabel(tool)} · ${directory}`;
}

export function embeddedDisplayNames(entries: readonly EmbeddedTerminal[], nameOf: (entry: EmbeddedTerminal) => string = entry => entry.terminal.display_name): Map<string, string> {
  const groups = new Map<string, { entry: EmbeddedTerminal; name: string }[]>();
  for (const entry of entries) {
    const name = nameOf(entry);
    const key = `${entry.terminal.working_directory}\0${name}`;
    const rows = groups.get(key);
    if (rows) rows.push({ entry, name });
    else groups.set(key, [{ entry, name }]);
  }
  const names = new Map<string, string>();
  for (const rows of groups.values()) {
    rows.forEach(({ entry, name }, index) => names.set(terminalKey(entry.terminal), rows.length > 1 ? `${name} #${index + 1}` : name));
  }
  return names;
}

