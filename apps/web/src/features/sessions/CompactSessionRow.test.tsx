// @vitest-environment jsdom
import { act, StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { expect, test, vi } from "vitest";
import { CompactSessionRow } from "./CompactSessionRow";
import { sessionModelConfigLabel } from "../model-configs/SessionModelConfig";
import { readConversation } from "../../lib/bridge";
import type { ConversationRead, SessionSummary } from "../../lib/model";

vi.mock("../../lib/bridge", () => ({ readConversation: vi.fn() }));
(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
const session = (id: string): SessionSummary => ({ id, tool: "codex", name: id, project: "/project", status: "idle", guardEnabled: false, guardAttempt: 0, updatedLabel: "now", preview: "user prompt" });
const record = (id: string, text: string): ConversationRead => ({ conversation: { session_id: id, status: "idle", actions: { send: false, stop: false, fork: false, guard: false } }, history: { truncated: false, messages: [{ id: "reply", role: "assistant", text }] } });

for (const surface of ["inner"] as const) test(`${surface} late replies never replace another session and losing freshness hides cached text`, async () => {
  const container = document.createElement("div"); document.body.appendChild(container);
  const root = createRoot(container);
  let finish!: (value: ConversationRead) => void;
  vi.mocked(readConversation).mockImplementation(id => id === "old" ? new Promise(resolve => { finish = resolve; }) : Promise.resolve(record(id, "new answer")));
  const render = (id: string, available = true) => act(async () => root.render(<StrictMode><CompactSessionRow name={id} kind="native" session={session(id)} available={available} actions={null} completion={false} refreshKey={0} onOpen={() => undefined} onDragStart={() => undefined} onDragEnd={() => undefined} /></StrictMode>));
  try {
    await render("old");
    expect(vi.mocked(readConversation).mock.calls.filter(([id]) => id === "old")).toHaveLength(1);
    await render("new");
    expect(container.textContent).toContain("new answer");
    await act(async () => finish(record("old", "stale answer")));
    expect(container.textContent).not.toContain("stale answer");
    await render("new", false);
    expect(container.textContent).not.toContain("new answer");
    expect(container.textContent).not.toContain("user prompt");
  } finally { await act(async () => root.unmount()); container.remove(); vi.clearAllMocks(); }
});

test("compact rows add the shared configuration label to their hover hints only when known", async () => {
  expect([sessionModelConfigLabel({ source: "saved", config_id: "c", revision: 0, name: "开发配置" }), sessionModelConfigLabel({ source: "local_default" }), sessionModelConfigLabel(null),
    sessionModelConfigLabel({ source: "local_default" }, { source: "external", switched_after_creation: false }), sessionModelConfigLabel(undefined, { source: "unavailable" })])
    .toEqual(["开发配置", "本机默认配置", "来源未知", "外部配置", "配置读取异常"]);
  vi.mocked(readConversation).mockResolvedValue(record("hint", "最近回复"));
  const container = document.createElement("div"); document.body.appendChild(container);
  const root = createRoot(container);
  const render = (configLabel?: string) => act(async () => root.render(<CompactSessionRow name="会话" kind="native" session={session("hint")} available configLabel={configLabel} actions={null} completion={false} refreshKey={0} onOpen={() => undefined} onDragStart={() => undefined} onDragEnd={() => undefined} />));
  try {
    await render("开发配置");
    expect(container.querySelector(".compact-session-open")?.getAttribute("title")).toBe("会话\n配置：开发配置");
    expect(container.querySelector(".compact-session-preview")?.getAttribute("title")).toBe("最近回复\n配置：开发配置");
    await render();
    expect(container.querySelector(".compact-session-open")?.getAttribute("title")).toBe("会话");
    expect(container.querySelector(".compact-session-preview")?.getAttribute("title")).toBe("最近回复");
  } finally { await act(async () => root.unmount()); container.remove(); vi.clearAllMocks(); }
});

for (const surface of ["inner"] as const) test(`ADR0423/ADR0551 ${surface} rows show a compact pulsing indicator only while replying`, async () => {
  vi.mocked(readConversation).mockResolvedValue(record("label", "最近回复"));
  const container = document.createElement("div"); document.body.appendChild(container);
  const root = createRoot(container);
  const render = (replyStatus: "working" | null) => act(async () => root.render(
    <CompactSessionRow name="会话" kind="native" session={session("label")} available replyStatus={replyStatus} actions={null} completion={false} refreshKey={0} onOpen={() => undefined} onDragStart={() => undefined} onDragEnd={() => undefined} />));
  try {
    await render("working");
    const working = container.querySelector(".reply-status.working");
    expect(working?.textContent).toBe("");
    expect(working?.getAttribute("aria-label")).toBe("回复中");
    expect(working?.getAttribute("title")).toBe("回复中");
    expect(working?.querySelectorAll(".reply-status-dots i")).toHaveLength(3);
    await render(null);
    expect(container.querySelector(".reply-status")).toBeNull();
    expect(container.querySelector(".status-pill")).toBeNull();
  } finally { await act(async () => root.unmount()); container.remove(); vi.clearAllMocks(); }
});

for (const surface of ["inner"] as const) test(`ADR0424 ${surface} rows show the latest user prompt until the first assistant reply arrives`, async () => {
  const container = document.createElement("div"); document.body.appendChild(container);
  const root = createRoot(container);
  const userOnly = (id: string, text: string): ConversationRead => ({
    conversation: { session_id: id, status: "in_progress", actions: { send: false, stop: true, fork: false, guard: false } },
    history: { truncated: false, messages: [{ id: "u1", role: "user", text }] },
  });
  const empty = (id: string): ConversationRead => ({
    conversation: { session_id: id, status: "idle", actions: { send: false, stop: false, fork: false, guard: false } },
    history: { truncated: false, messages: [] },
  });
  const render = (s: SessionSummary, available = true) => act(async () => root.render(
    <CompactSessionRow name="pi · demo" tool="pi" kind="native" session={s} available={available} actions={null} completion={false} refreshKey={0} onOpen={() => undefined} onDragStart={() => undefined} onDragEnd={() => undefined} />));
  const preview = () => container.querySelector(".compact-session-preview")?.textContent;
  try {
    vi.mocked(readConversation).mockResolvedValueOnce(empty("pi:home:p1"));
    await render({ ...session("pi:home:p1"), tool: "pi", notStarted: true, updatedLabel: "t0" });
    expect(preview()).toBe("暂无回复");

    vi.mocked(readConversation).mockResolvedValueOnce(userOnly("pi:home:p1", "分析 sample-app 的依赖\n并给出结论"));
    await render({ ...session("pi:home:p1"), tool: "pi", status: "working", notStarted: false, updatedLabel: "t1", nativeTurnId: "pi-hook:1:1:1" });
    expect(preview()).toBe("提问：分析 sample-app 的依赖 并给出结论");

    vi.mocked(readConversation).mockResolvedValueOnce(record("pi:home:p1", "已完成分析。"));
    await render({ ...session("pi:home:p1"), tool: "pi", status: "completed", notStarted: false, updatedLabel: "t2", nativeTurnId: "pi-hook:1:1:1" });
    expect(preview()).toBe("已完成分析。");

    await render({ ...session("pi:home:p1"), tool: "pi", status: "completed", notStarted: false, updatedLabel: "t2" }, false);
    expect(preview()).toBe("暂无回复");
  } finally { await act(async () => root.unmount()); container.remove(); vi.clearAllMocks(); }
});
