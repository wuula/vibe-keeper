import { describe, expect, it } from "vitest";
import type { EmbeddedTerminal, TerminalSummary } from "./api";
import { currentTerminalSessionId, embeddedDisplayNames, terminalForSession, terminalSecondaryLine } from "./terminalRuntime";

const terminal = (overrides: Partial<TerminalSummary> = {}): TerminalSummary => ({
  terminal_id: "a72e1026-f717-4d58-8fb5-2733a22c69d4", host_generation: "31d94f29-eb37-4022-a545-51551a27950c",
  display_name: "Codex · workspace", working_directory: "/work", command: "codex", connected: true, state: "running", revision: 1, ...overrides,
});
const entry = (terminalId: string, displayName = "Codex · workspace"): EmbeddedTerminal => ({ terminal: terminal({ terminal_id: terminalId, display_name: displayName }), tool: "codex", context_session_id: null });

describe("embedded terminal presentation", () => {
  it("requires the current shell-first session and never falls back to historical associations", () => {
    const row = { ...entry("one"), shell_first: true, linked_session_id: "old", associated_session_ids: ["old"] };
    expect(currentTerminalSessionId(row)).toBeUndefined();
    expect(currentTerminalSessionId({ ...row, active_session_id: null })).toBeUndefined();
    expect(currentTerminalSessionId({ ...row, active_session_id: "" })).toBeUndefined();
    expect(currentTerminalSessionId({ ...row, active_session_id: "current" })).toBe("current");
    expect(row.linked_session_id).toBe("old");
    expect(row.associated_session_ids).toEqual(["old"]);
  });

  it("preserves legacy linking without accepting unavailable terminal generations", () => {
    const row = { ...entry("one"), linked_session_id: "legacy" };
    expect(currentTerminalSessionId(row)).toBe("legacy");
    expect(currentTerminalSessionId({ ...row, shell_first: false })).toBe("legacy");
    for (const state of ["unknown", "creating", "ended"] as const) {
      expect(currentTerminalSessionId({ ...row, terminal: { ...row.terminal, state } })).toBeUndefined();
      expect(currentTerminalSessionId({ ...row, shell_first: true, active_session_id: "current", terminal: { ...row.terminal, state } })).toBeUndefined();
    }
    expect(currentTerminalSessionId(undefined)).toBeUndefined();
  });

  it("finds the terminal of a session by what it shows, then by a unique running holder", () => {
    const shell = (id: string, extra: Partial<EmbeddedTerminal>) => ({ ...entry(id), shell_first: true, ...extra });
    const held = shell("held", { active_session_id: "other", associated_session_ids: ["target"] });
    const shown = shell("shown", { active_session_id: "target" });
    expect(terminalForSession([held, shown], "target")).toBe(shown);
    expect(terminalForSession([held], "target")).toBe(held);
    expect(terminalForSession([held, { ...held, terminal: terminal({ terminal_id: "again" }) }], "target")).toBeUndefined();
    expect(terminalForSession([{ ...held, terminal: terminal({ state: "ended" }) }], "target")).toBeUndefined();
    expect(terminalForSession([held, shown], "missing")).toBeUndefined();
  });

  it("uses PID when known and a short terminal id otherwise", () => {
    expect(terminalSecondaryLine(terminal({ process_id: 48291 }))).toBe("PID 48291");
    expect(terminalSecondaryLine(terminal())).toBe("a72e1026");
  });

  it.each<TerminalSummary["state"]>(["creating", "running", "ended", "unknown"])("keeps %s state out of the process identity", state => {
    expect(terminalSecondaryLine(terminal({ state }))).toBe("a72e1026");
    expect(terminalSecondaryLine(terminal({ state, process_id: 48291 }))).toBe("PID 48291");
  });

  it("numbers only duplicate names in the same directory", () => {
    const names = embeddedDisplayNames([entry("one"), entry("two"), entry("three", "shell · workspace"), entry("four", "Codex · workspace")]);
    expect(names.get("one:31d94f29-eb37-4022-a545-51551a27950c")).toBe("Codex · workspace #1");
    expect(names.get("two:31d94f29-eb37-4022-a545-51551a27950c")).toBe("Codex · workspace #2");
    expect(names.get("three:31d94f29-eb37-4022-a545-51551a27950c")).toBe("shell · workspace");
    expect(names.get("four:31d94f29-eb37-4022-a545-51551a27950c")).toBe("Codex · workspace #3");
  });
});

it("keeps recent observations separate from current and pins historical targets across twenty new sessions", async () => {
  const { recentTerminalSessionId, observedTerminalSessionId, terminalUuidTarget } = await import("./terminalRuntime");
  const row: EmbeddedTerminal = { ...entry("one"), shell_first: true, active_session_id: "forged-current", linked_session_id: "old",
    integration: { route: "codex_post_prompt_v1", runtime_generation: "runtime",
      capabilities: { recent_observation: true, origin_history: true, uuid_actions: true },
      recent: { session_id: "prompted", runtime_generation: "runtime", sequence: 1, observed_at_ms: 1 },
      origins: ["prompted", ...Array.from({length:20}, (_,i) => `new-${i}`)].map(session_id => ({session_id,runtime_generation:"runtime"})),
    } };
  expect(currentTerminalSessionId(row)).toBeUndefined();
  expect(recentTerminalSessionId(row)).toBe("prompted");
  expect(observedTerminalSessionId(row)).toBe("prompted");
  const pinned = terminalUuidTarget(row,"prompted");
  if (row.integration?.route !== "codex_post_prompt_v1") throw new Error("fixture");
  row.integration.recent = {session_id:"new-19",runtime_generation:"runtime",sequence:2,observed_at_ms:2};
  expect(recentTerminalSessionId(row)).toBe("new-19");
  expect(terminalUuidTarget(row,"prompted")).toEqual(pinned);
  expect(terminalUuidTarget(row,"unobserved")).toBeUndefined();
  row.integration.recent.runtime_generation = "stale-runtime";
  expect(recentTerminalSessionId(row)).toBeUndefined();
  expect(currentTerminalSessionId({...row,integration:{route:"future"} as never})).toBeUndefined();
});

describe("ADR0365 display-only title session", () => {
  const base = (): EmbeddedTerminal => ({ ...entry("shell", "shell · workspace"), tool: null, shell_first: true, active_session_id: null, title_session_id: "codex:titled" });
  it("shows the title hint only when no exact link exists, never as the current session", async () => {
    const { displayTerminalSessionId } = await import("./terminalRuntime");
    expect(displayTerminalSessionId(base())).toBe("codex:titled");
    expect(currentTerminalSessionId(base())).toBeUndefined();
    expect(displayTerminalSessionId({ ...base(), active_session_id: "codex:exact" })).toBe("codex:exact");
    expect(displayTerminalSessionId({ ...base(), title_session_id: null })).toBeUndefined();
    expect(displayTerminalSessionId({ ...base(), shell_first: false })).toBeUndefined();
    for (const state of ["unknown", "creating", "ended"] as const) expect(displayTerminalSessionId({ ...base(), terminal: { ...base().terminal, state } })).toBeUndefined();
  });

  it("labels a title-hinted Shell as Codex and otherwise keeps the terminal tool", async () => {
    const { displayTerminalTool } = await import("./terminalRuntime");
    expect(displayTerminalTool(base(), [])).toBe("codex");
    expect(displayTerminalTool(base(), [{ id: "codex:titled", tool: "codex" }])).toBe("codex");
    expect(displayTerminalTool({ ...base(), title_session_id: null }, [])).toBeNull();
    expect(displayTerminalTool({ ...base(), active_session_id: "claude:exact" }, [{ id: "claude:exact", tool: "claude" }])).toBe("claude");
    // ADR0464: an exact link not yet in the summaries shows the tool its id encodes.
    expect(displayTerminalTool({ ...base(), title_session_id: null, active_session_id: "antigravity:097de83360c6:a0000003-0003-4000-8000-000000000003" }, [])).toBe("antigravity");
    expect(displayTerminalTool({ ...base(), title_session_id: null, active_session_id: "pi:abc:1" }, [])).toBe("pi");
    expect(displayTerminalTool({ ...base(), title_session_id: null, active_session_id: "future:abc:1" }, [])).toBeNull();
    expect(displayTerminalTool({ ...base(), title_session_id: null, active_session_id: null }, [])).toBeNull();
  });
});

describe("ADR0365 display-only terminal name", () => {
  const shellRow = (id = "shell"): EmbeddedTerminal => ({ ...entry(id, "Shell"), tool: null, terminal: { ...terminal({ terminal_id: id, display_name: "Shell" }), working_directory: "/Users/dev/vibe-keeper/" } });
  it("names a default Shell showing an AI tool like a launched terminal and leaves others unchanged", async () => {
    const { displayTerminalName } = await import("./terminalRuntime");
    expect(displayTerminalName(shellRow(), "codex")).toBe("Codex · vibe-keeper");
    expect(displayTerminalName(shellRow(), "claude")).toBe("Claude Code · vibe-keeper");
    expect(displayTerminalName(shellRow(), "antigravity")).toBe("Antigravity CLI · vibe-keeper");
    expect(displayTerminalName(shellRow(), "pi")).toBe("pi · vibe-keeper");
    expect(displayTerminalName(shellRow(), null)).toBe("Shell");
    expect(displayTerminalName({ ...shellRow(), terminal: { ...shellRow().terminal, display_name: "My shell" } }, "codex")).toBe("My shell");
    expect(displayTerminalName(entry("ai"), "codex")).toBe("Codex · workspace");
  });

  it("numbers duplicates by the displayed name", async () => {
    const { displayTerminalName } = await import("./terminalRuntime");
    const launched: EmbeddedTerminal = { ...entry("launched", "Codex · vibe-keeper"), terminal: { ...terminal({ terminal_id: "launched", display_name: "Codex · vibe-keeper" }), working_directory: "/Users/dev/vibe-keeper/" } };
    const rows = [shellRow("manual"), launched, shellRow("idle")];
    const names = embeddedDisplayNames(rows, row => displayTerminalName(row, row.terminal.terminal_id === "idle" ? null : "codex"));
    const key = (id: string) => `${id}:31d94f29-eb37-4022-a545-51551a27950c`;
    expect(names.get(key("manual"))).toBe("Codex · vibe-keeper #1");
    expect(names.get(key("launched"))).toBe("Codex · vibe-keeper #2");
    expect(names.get(key("idle"))).toBe("Shell");
  });
});

describe("ADR0566 another AI tool started after the first one exited", () => {
  const TOOLS = ["codex", "claude", "antigravity", "pi"] as const;
  const labels = { codex: "Codex", claude: "Claude Code", antigravity: "Antigravity CLI", pi: "pi" };
  it("shows the foreground tool for every launch and follow-up pair, before it has a session", async () => {
    const { displayTerminalTool, displayTerminalName } = await import("./terminalRuntime");
    for (const launched of TOOLS) for (const now of TOOLS) {
      const row: EmbeddedTerminal = { ...entry("one", `${labels[launched]} · work`), tool: launched, shell_first: true, active_session_id: null, linked_session_id: `${launched}:abc:old`, foreground_tool: now };
      expect(displayTerminalTool(row, [])).toBe(now);
      expect(displayTerminalName(row, now)).toBe(`${labels[now]} · work`);
      expect(currentTerminalSessionId(row)).toBeUndefined();
    }
  });

  it("drops Codex-only hints and observations, keeps an exact session, and falls back without evidence", async () => {
    const { displayTerminalSessionId, displayTerminalTool, displayTerminalName, observedTerminalSessionId } = await import("./terminalRuntime");
    const row: EmbeddedTerminal = { ...entry("one", "Codex · work"), shell_first: true, active_session_id: null, title_session_id: "codex:abc:old", foreground_tool: "antigravity" };
    expect(displayTerminalSessionId(row)).toBeUndefined();
    expect(displayTerminalTool(row, [{ id: "codex:abc:old", tool: "codex" }])).toBe("antigravity");
    const owned: EmbeddedTerminal = { ...row, integration: { route: "codex_post_prompt_v1", runtime_generation: "r", capabilities: { recent_observation: true, origin_history: true, uuid_actions: true }, recent: { session_id: "codex:abc:old", runtime_generation: "r", sequence: 1, observed_at_ms: 1 } } };
    expect(observedTerminalSessionId(owned)).toBeUndefined();
    expect(displayTerminalTool(owned, [])).toBe("antigravity");
    expect(observedTerminalSessionId({ ...owned, foreground_tool: "codex" })).toBe("codex:abc:old");
    expect(displayTerminalTool({ ...row, active_session_id: "claude:abc:1" }, [])).toBe("claude");
    expect(displayTerminalTool({ ...row, title_session_id: null, foreground_tool: undefined }, [])).toBe("codex");
    expect(displayTerminalName({ ...row, terminal: { ...row.terminal, display_name: "我的终端" } }, "antigravity")).toBe("我的终端");
  });
});
