import { describe, expect, it } from "vitest";
import { clearRecentDirectories, embeddedSessionPreset, mergeRecentDirectories, normalizeRecentDirectory, readRecentDirectories, rememberDirectory, removeRecentDirectory } from "./newSessionState";
import { browserPreview } from "../../lib/model";
import type { EmbeddedTerminal } from "../workspace/api";

function storage() {
  const values = new Map<string, string>();
  return { values, getItem: (key: string) => values.get(key) ?? null, setItem: (key: string, value: string) => { values.set(key, value); }, removeItem: (key: string) => { values.delete(key); } };
}

describe("recent successful session directories", () => {
  it("lists a folder once whatever trailing separator the picker or history used (ADR0368)", () => {
    expect(["/work/a/", "/work/a//", "/", "C:\\", "C:\\work\\", "\\\\host\\share\\"].map(normalizeRecentDirectory))
      .toEqual(["/work/a", "/work/a", "/", "C:\\", "C:\\work", "\\\\host\\share"]);
    const saved = storage();
    saved.setItem("vibe.session.recentDirectories", JSON.stringify(["/work/a/", "/work/b", "/work/a"]));
    expect(readRecentDirectories(saved)).toEqual(["/work/a", "/work/b"]);
    expect(mergeRecentDirectories(readRecentDirectories(saved), ["/work/b", "/work/a", "/work/c"])).toEqual(["/work/a", "/work/b", "/work/c"]);
    expect(rememberDirectory("/work/b/", saved)).toEqual(["/work/b", "/work/a"]);
    expect(removeRecentDirectory("/work/a", saved)).toEqual(["/work/b"]);
  });
  it("removes only the exact history entry and keeps the remaining order across reads", () => {
    const saved = storage();
    rememberDirectory("/work/project child", saved);
    rememberDirectory("/work/project", saved);
    rememberDirectory("C:\\中文 directory", saved);
    expect(removeRecentDirectory("/work/project", saved)).toEqual(["C:\\中文 directory", "/work/project child"]);
    expect(readRecentDirectories(saved)).toEqual(["C:\\中文 directory", "/work/project child"]);
    expect(removeRecentDirectory("/missing", saved)).toEqual(readRecentDirectories(saved));
    removeRecentDirectory("C:\\中文 directory", saved);
    expect(removeRecentDirectory("/work/project child", saved)).toEqual([]);
    expect(saved.getItem("vibe.session.recentDirectories")).toBeNull();
  });

  it("can forget a record for this form even when storage cannot be changed", () => {
    const unavailable = { getItem: () => '["/work/first","/work/second"]', setItem: () => { throw new Error(); }, removeItem: () => { throw new Error(); } };
    expect(removeRecentDirectory("/work/first", unavailable)).toEqual(["/work/second"]);
  });

  it("keeps at most twenty paths in recent-first order and moves duplicates", () => {
    const saved = storage();
    for (let index = 0; index < 25; index++) rememberDirectory(`/work/${index}`, saved);
    expect(readRecentDirectories(saved)).toHaveLength(20);
    expect(rememberDirectory("/work/20", saved).slice(0, 3)).toEqual(["/work/20", "/work/24", "/work/23"]);
    clearRecentDirectories(saved);
    expect(readRecentDirectories(saved)).toEqual([]);
  });

  it("preserves literal spaces, punctuation and Windows paths without interpreting commands", () => {
    const saved = storage();
    const path = "C:\\中文 directory\\name ' ; $ ";
    expect(rememberDirectory(path, saved)).toEqual([path]);
  });

  it("ignores malformed, oversized, duplicate and control-character data", () => {
    const saved = storage();
    saved.setItem("vibe.session.recentDirectories", JSON.stringify([null, 1, "", "/work", "/work", "/bad\npath", "x".repeat(32769)]));
    expect(readRecentDirectories(saved)).toEqual(["/work"]);
    expect(rememberDirectory("\u0000", saved)).toEqual(["/work"]);
    saved.setItem("vibe.session.recentDirectories", "not json");
    expect(readRecentDirectories(saved)).toEqual([]);
  });

  it("does not fail confirmed launches when browser storage is unavailable", () => {
    const unavailable = { getItem: () => { throw new Error(); }, setItem: () => { throw new Error(); }, removeItem: () => { throw new Error(); } };
    expect(readRecentDirectories(unavailable)).toEqual([]);
    expect(rememberDirectory("/work", unavailable)).toEqual(["/work"]);
    expect(() => clearRecentDirectories(unavailable)).not.toThrow();
    expect(readRecentDirectories()).toEqual([]);
  });
});

describe("source session defaults", () => {
  const session = browserPreview().sessions[0];
  const terminal: EmbeddedTerminal = { terminal: { terminal_id: "terminal-id", host_generation: "generation", working_directory: session.project, display_name: "shell", command: "shell", state: "running", connected: false, revision: 1 }, tool: null, context_session_id: null };

  it("ADR0566 does not offer the exited tool's session or config once another tool runs without a session", () => {
    const launched: EmbeddedTerminal = { ...terminal, tool: session.tool, linked_session_id: session.id, title_session_id: session.id };
    const other = session.tool === "antigravity" ? "pi" : "antigravity";
    expect(embeddedSessionPreset({ ...launched, foreground_tool: other }, [session])).toEqual({ directory: session.project, tool: other, originTerminal: terminal.terminal });
    expect(embeddedSessionPreset({ ...launched, foreground_tool: session.tool }, [session])).toEqual(embeddedSessionPreset(launched, [session]));
    expect(embeddedSessionPreset({ ...launched, active_session_id: session.id, foreground_tool: other }, [session]).continuationSource?.session_id).toBe(session.id);
  });

  it("only uses the exact fresh linked session, never a same-directory or context guess", () => {
    expect(embeddedSessionPreset(terminal, [session]).configSource).toBeUndefined();
    expect(embeddedSessionPreset({ ...terminal, context_session_id: session.id }, [session]).configSource).toBeUndefined();
    const linked = { ...terminal, linked_session_id: session.id };
    expect(embeddedSessionPreset(linked, [session])).toEqual({ directory: session.project, tool: session.tool, originTerminal: terminal.terminal, configSource: { kind: "session", session_id: session.id, expected_directory: session.project } });
    expect(embeddedSessionPreset(linked, [{ ...session, stale: true }]).configSource).toBeUndefined();
    expect(embeddedSessionPreset(linked, [{ ...session, project: "/other" }]).configSource).toBeUndefined();
  });

  it("exports only an exact active session; linked/context IDs cannot authorize context", () => {
    expect(embeddedSessionPreset({ ...terminal, linked_session_id: session.id, context_session_id: session.id }, [session]).continuationSource).toBeUndefined();
    expect(embeddedSessionPreset({ ...terminal, active_session_id: session.id }, [session]).continuationSource).toEqual({ session_id: session.id, runtime_generation: null, terminal: { terminal_id: "terminal-id", host_generation: "generation" } });
    expect(embeddedSessionPreset({ ...terminal, active_session_id: session.id }, [{ ...session, stale: true }]).continuationSource).toBeUndefined();
  });

  it("uses the exact terminal generation when only its recorded tool is available", () => {
    expect(embeddedSessionPreset({ ...terminal, tool: "claude" }, [session])).toEqual({ directory: session.project, tool: "claude", originTerminal: terminal.terminal, configSource: { kind: "terminal", terminal_id: "terminal-id", host_generation: "generation" } });
  });

  it("uses a fresh terminal-title hint only as a Codex context source (ADR0358)", () => {
    const codex = { ...session, tool: "codex" as const, project: "/work/sub" };
    const titled = embeddedSessionPreset({ ...terminal, title_session_id: codex.id }, [codex]);
    expect(titled.sourceOrigin).toBe("title");
    expect(titled.directory).toBe("/work/sub");
    expect(titled.continuationSource).toEqual({ session_id: codex.id, runtime_generation: null, terminal: { terminal_id: "terminal-id", host_generation: "generation" } });
    expect(titled.configSource).toEqual({ kind: "terminal", terminal_id: "terminal-id", host_generation: "generation" });
    expect(embeddedSessionPreset({ ...terminal, title_session_id: codex.id }, [{ ...codex, stale: true }]).continuationSource).toBeUndefined();
    expect(embeddedSessionPreset({ ...terminal, title_session_id: codex.id }, [{ ...codex, tool: "claude" }]).continuationSource).toBeUndefined();
    const both = embeddedSessionPreset({ ...terminal, active_session_id: session.id, title_session_id: codex.id }, [session, codex]);
    expect(both.sourceOrigin).toBe("active");
    expect(both.continuationSource?.session_id).toBe(session.id);
  });
});
