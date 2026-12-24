// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { conversationTimeline, groupConversationMessages, NativeSessionWorkspace, SessionDetail } from "./SessionsPage";
import { readConversation } from "../../lib/bridge";
import type { ConversationRead, SessionSummary } from "../../lib/model";

vi.mock("../../lib/bridge", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../../lib/bridge")>();
  return { ...actual, readConversation: vi.fn() };
});

const read = vi.mocked(readConversation);
(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const session = (id: string): SessionSummary => ({ id, tool: "codex", name: "会话", project: "~/project", status: "idle", guardEnabled: false, guardAttempt: 0, updatedLabel: "2026-10-14T00:00:00Z", preview: "" });
const conversation = (id: string, messages: { id: string; role: "user" | "assistant"; text: string }[]): ConversationRead => ({ conversation: { session_id: id, status: "idle", actions: { send: false, stop: false, fork: false, guard: false } }, history: { messages, truncated: false } });
const question = { id: "u1", role: "user" as const, text: "第一个问题" };

let container: HTMLDivElement;
let root: Root;
beforeEach(() => { container = document.createElement("div"); document.body.appendChild(container); root = createRoot(container); });
afterEach(async () => { await act(async () => root.unmount()); container.remove(); vi.clearAllMocks(); });

const flush = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)); });
const render = async (node: React.ReactElement) => { await act(async () => root.render(node)); await flush(); };
// ADR0468: reading tools are icon buttons, so match the accessible name as well as visible text.
const button = (label: string) => Array.from(container.querySelectorAll("button")).find((element) => element.textContent?.includes(label) || element.getAttribute("aria-label")?.includes(label));
const answers = () => Array.from(container.querySelectorAll<HTMLElement>(".message.assistant .message-text"));

test("T30 read-only workspace hides working status and closes without a session action", async () => {
  read.mockResolvedValue(conversation("s1", [question]));
  const close = vi.fn();
  await render(<NativeSessionWorkspace session={{ ...session("s1"), status: "working", guardEnabled: true }} announce={() => undefined} onClose={close} />);
  expect(container.querySelector(".status-pill")).toBeNull();
  expect(container.querySelector(".workspace-guard")).toBeNull();
  await act(async () => container.querySelector<HTMLButtonElement>('[aria-label="返回"]')!.click());
  expect(close).toHaveBeenCalledOnce();
});

test("ADR0482 the record opens straight on its conversation, with no rule-log page", async () => {
  read.mockResolvedValue(conversation("s1", [question]));
  await render(<NativeSessionWorkspace session={session("s1")} announce={() => undefined} onClose={() => undefined} />);
  expect(read).toHaveBeenCalledWith("s1");
  expect(container.textContent).toContain(question.text);
  expect(container.querySelector('[role="tab"]')).toBeNull();
  expect(container.textContent).not.toContain("触发规则日志");
});

test("T30 losing the verified session removes records and leaves a close action", async () => {
  read.mockResolvedValue(conversation("s1", [question]));
  const close = vi.fn();
  await render(<NativeSessionWorkspace session={session("s1")} announce={() => undefined} onClose={close} />);
  expect(container.textContent).toContain(question.text);
  await render(<NativeSessionWorkspace announce={() => undefined} onClose={close} />);
  expect(container.textContent).not.toContain(question.text);
  expect(container.textContent).toContain("会话不可用，请刷新列表后重试。");
  await act(async () => container.querySelector<HTMLButtonElement>('[aria-label="返回"]')!.click());
  expect(close).toHaveBeenCalledOnce();
});

test("keeps the newest answer expanded while following and leaves earlier answers collapsed", async () => {
  read.mockResolvedValue(conversation("s1", [question, { id: "a1", role: "assistant", text: "较早的回答" }, { id: "u2", role: "user", text: "第二个问题" }, { id: "a2", role: "assistant", text: "最新的回答" }]));
  await render(<SessionDetail session={session("s1")} announce={() => undefined} />);
  expect(answers()).toHaveLength(2);
  expect(answers()[0].classList.contains("expanded")).toBe(false);
  expect(answers()[1].classList.contains("expanded")).toBe(true);

  // New content for the tail arrives while following: it must stay expanded instead of collapsing.
  read.mockResolvedValue(conversation("s1", [question, { id: "a1", role: "assistant", text: "较早的回答" }, { id: "u2", role: "user", text: "第二个问题" }, { id: "a2", role: "assistant", text: "最新的回答\n\n追加的新内容" }]));
  await render(<SessionDetail session={session("s1")} announce={() => undefined} reload={1} />);
  await flush();
  expect(container.textContent).toContain("追加的新内容");
  expect(answers()[1].classList.contains("expanded")).toBe(true);
});

test("renders desktop answers with the shared safe Markdown renderer", async () => {
  read.mockResolvedValue(conversation("s1", [
    question,
    { id: "a1", role: "assistant", text: "**重点**\n\n```ts\nconst value = 1;\n```\n\n| A | B |\n|---|---|\n| 1 | 2 |" },
  ]));
  await render(<SessionDetail session={session("s1")} announce={() => undefined} />);
  const body = container.querySelector(".message.assistant .message-text .message-markdown");
  expect(body?.querySelector("strong")?.textContent).toBe("重点");
  expect(body?.querySelector(".markdown-code")).not.toBeNull();
  expect(body?.querySelector("table")).not.toBeNull();
});

test("keeps the last successful record without read time when a later read fails", async () => {
  read.mockResolvedValue(conversation("s1", [question, { id: "a1", role: "assistant", text: "已确认的回答" }]));
  await render(<SessionDetail session={session("s1")} announce={() => undefined} />);
  expect(container.textContent).toContain("已确认的回答");
  read.mockRejectedValue(new Error("service unavailable"));
  await render(<SessionDetail session={session("s1")} announce={() => undefined} reload={1} />);
  await flush();
  expect(container.textContent).toContain("已确认的回答");
  expect(container.textContent).toContain("记录暂时无法读取");
  expect(container.textContent).not.toContain("最后成功读取");
});

test("shows the current native reply error after partial conversation history", async () => {
  read.mockResolvedValue({
    ...conversation("s1", [question, { id: "a1", role: "assistant", text: "已经完成的部分" }]),
    error_detail: "API Error: quota exceeded",
    conversation: { session_id: "s1", status: "idle", actions: { send: false, stop: false, fork: false, guard: false } },
  } as ConversationRead);
  await render(<SessionDetail session={session("s1")} announce={() => undefined} />);
  expect(container.textContent).toContain("已经完成的部分");
  expect(container.querySelector('[role="alert"]')?.textContent).toContain("回复出错了");
  expect(container.querySelector('[role="alert"]')?.textContent).toContain("API Error: quota exceeded");
});

test("shows a structured error between its failed turn and a later working turn", async () => {
  read.mockResolvedValue({
    conversation: { session_id: "s1", status: "in_progress", actions: { send: false, stop: false, fork: false, guard: false }, native_turn_id: "turn-b" },
    history: {
      truncated: false,
      messages: [
        { id: "u1", role: "user", text: "hi", native_turn_id: "turn-a" },
        { id: "u2", role: "user", text: "继续", native_turn_id: "turn-b" },
      ],
      diagnostics: [{ id: "e1", kind: "error", text: "temporary native capacity error", native_turn_id: "turn-a", recorded_at: "2026-10-14T13:48:11Z" }],
    },
  });
  await render(<SessionDetail session={session("s1")} announce={() => undefined} />);
  const rows = Array.from(container.querySelectorAll(".conversation > article"));
  expect(rows).toHaveLength(3);
  expect(rows[0].textContent).toContain("hi");
  expect(rows[1].textContent).toContain("temporary native capacity error");
  expect(rows[2].textContent).toContain("继续");
  expect(container.querySelectorAll('[aria-label="复制问题"]')).toHaveLength(2);
});

test("keeps adjacent messages from distinct native turns in separate frames", async () => {
  const messages = [
    { id: "u1", role: "user" as const, text: "第一轮", native_turn_id: "turn-a" },
    { id: "u2", role: "user" as const, text: "第二轮", native_turn_id: "turn-b" },
  ];
  expect(groupConversationMessages(messages).map((group) => group.text)).toEqual(["第一轮", "第二轮"]);
  expect(conversationTimeline(messages, []).map((item) => item.kind === "message" ? item.group.text : item.diagnostic.text)).toEqual(["第一轮", "第二轮"]);

  read.mockResolvedValue({
    conversation: { session_id: "s1", status: "idle", actions: { send: false, stop: false, fork: false, guard: false } },
    history: { truncated: false, messages },
  });
  await render(<SessionDetail session={session("s1")} announce={() => undefined} />);
  expect(container.querySelectorAll(".conversation > .message.user")).toHaveLength(2);
  expect(Array.from(container.querySelectorAll(".message.user .message-text"), (node) => node.textContent)).toEqual(["第一轮", "第二轮"]);
});

test("still merges adjacent same-turn and legacy messages", () => {
  expect(groupConversationMessages([
    { id: "u1", role: "user", text: "第一段", native_turn_id: "turn-a" },
    { id: "u2", role: "user", text: "第二段", native_turn_id: "turn-a" },
  ])).toHaveLength(1);
  expect(groupConversationMessages([
    { id: "u1", role: "user", text: "旧记录" },
    { id: "u2", role: "user", text: "带回合记录", native_turn_id: "turn-a" },
  ])).toHaveLength(1);
});

test("does not repeat a terminal error already present as a structured diagnostic", async () => {
  read.mockResolvedValue({
    error_detail: "same native error",
    conversation: { session_id: "s1", status: "failed", actions: { send: false, stop: false, fork: false, guard: false }, native_turn_id: "turn-a" },
    history: {
      truncated: false,
      messages: [{ ...question, native_turn_id: "turn-a" }],
      diagnostics: [{ id: "e1", kind: "error", text: "same native error", native_turn_id: "turn-a" }],
    },
  });
  await render(<SessionDetail session={session("s1")} announce={() => undefined} />);
  expect(container.querySelectorAll('[role="alert"]')).toHaveLength(1);
  expect(container.querySelector('[role="alert"]')?.textContent).toContain("same native error");
});

test("shows a fallback for a failed reply without inventing a history message", async () => {
  read.mockResolvedValue({
    ...conversation("s1", [question]),
    conversation: { session_id: "s1", status: "failed", actions: { send: false, stop: false, fork: false, guard: false } },
  });
  await render(<SessionDetail session={session("s1")} announce={() => undefined} />);
  expect(container.querySelector('[role="alert"]')?.textContent).toContain("本次回复未能完成");
  expect(answers()).toHaveLength(0);
  expect(container.textContent).not.toContain("暂无对话记录");
});

test("ADR0483 pauses following after an upward scroll and a floating button resumes from the newest answer", async () => {
  read.mockResolvedValue(conversation("s1", [question, { id: "a1", role: "assistant", text: "最新的回答" }]));
  await render(<SessionDetail session={session("s1")} announce={() => undefined} />);
  const log = container.querySelector<HTMLDivElement>(".conversation")!;
  Object.defineProperty(log, "scrollHeight", { value: 1000, configurable: true });
  Object.defineProperty(log, "clientHeight", { value: 200, configurable: true });
  log.scrollTop = 100;
  await act(async () => log.dispatchEvent(new Event("scroll")));
  // ADR0483: scrolled up, "back to latest" floats at the foot; using it resumes following and hides it.
  expect(container.querySelector(".conversation-frame > .conversation-latest")).not.toBeNull();
  expect(container.textContent).not.toContain("仅查看最近对话");
  await act(async () => button("回到最新")!.click());
  expect(button("回到最新")).toBeUndefined();
  expect(log.scrollTop).toBe(1000);
});

test("ignores a late answer from a superseded session", async () => {
  let releaseOld!: (value: ConversationRead) => void;
  read.mockImplementation((id: string) => id === "s1"
    ? new Promise<ConversationRead>((resolve) => { releaseOld = resolve; })
    : Promise.resolve(conversation("s2", [question, { id: "a1", role: "assistant", text: "新会话的回答" }])));
  await render(<SessionDetail session={session("s1")} announce={() => undefined} />);
  await render(<SessionDetail session={session("s2")} announce={() => undefined} />);
  expect(container.textContent).toContain("新会话的回答");
  await act(async () => releaseOld(conversation("s1", [question, { id: "a1", role: "assistant", text: "旧会话的回答" }])));
  await flush();
  expect(container.textContent).toContain("新会话的回答");
  expect(container.textContent).not.toContain("旧会话的回答");
});


test("keeps repeated Claude questions separated by their native errors", () => {
  const messages = [
    { id: "u1", role: "user" as const, text: "hi" },
    { id: "u2", role: "user" as const, text: "hi" },
    { id: "a2", role: "assistant" as const, text: "recovered" },
  ];
  const diagnostics = [
    { id: "e1", kind: "error" as const, text: "error one", after_message_id: "u1" },
    { id: "e2", kind: "error" as const, text: "error two", after_message_id: "u2" },
  ];
  expect(conversationTimeline(messages, diagnostics).map(item => item.kind === "message" ? item.group.text : item.diagnostic.text))
    .toEqual(["hi", "error one", "hi", "error two", "recovered"]);
});


test("ignores a late conversation read while inactive and refreshes when reactivated", async () => {
  let release!: (value: ConversationRead) => void;
  read.mockResolvedValueOnce(conversation("s1", [question]));
  await render(<SessionDetail session={session("s1")} announce={() => undefined} />);
  read.mockReturnValueOnce(new Promise(resolve => { release = resolve; }));
  // ADR0483: refresh lives in the title bar, which bumps `reload`.
  await render(<SessionDetail session={session("s1")} announce={() => undefined} reload={1} />);
  await render(<SessionDetail session={session("s1")} announce={() => undefined} active={false} reload={1} />);
  await act(async () => release(conversation("s1", [{ id: "late", role: "assistant", text: "隐藏期间的迟到响应" }])));
  expect(container.textContent).toContain(question.text);
  expect(container.textContent).not.toContain("隐藏期间的迟到响应");
  read.mockResolvedValueOnce(conversation("s1", [question, { id: "new", role: "assistant", text: "重新激活后的记录" }]));
  await render(<SessionDetail session={session("s1")} announce={() => undefined} reload={1} />);
  expect(container.textContent).toContain("重新激活后的记录");
  expect(read).toHaveBeenCalledTimes(3);
});

test("T107 rejects a different UUID returned for the pinned read and discards old-generation content", async () => {
  const target={session_id:"s1",terminal_id:"terminal",host_generation:"host",runtime_generation:"runtime-one"};
  read.mockResolvedValue(conversation("s1",[{id:"old",role:"assistant",text:"old generation answer"}]));
  await render(<SessionDetail session={session("s1")} uuidTarget={target} announce={()=>undefined} />);
  expect(container.textContent).toContain("old generation answer");
  expect(read).toHaveBeenCalledWith("s1",target);
  read.mockResolvedValue(conversation("wrong",[{id:"wrong",role:"assistant",text:"wrong UUID answer"}]));
  await render(<SessionDetail session={session("s1")} uuidTarget={{...target,runtime_generation:"runtime-two"}} announce={()=>undefined} />);
  expect(container.textContent).not.toContain("old generation answer");
  expect(container.textContent).not.toContain("wrong UUID answer");
  expect(container.textContent).toContain("记录暂时无法读取");
});

test("ADR0503 scrolling up keeps the newest answer expanded and unchanged polls do not yank scrollTop", async () => {
  const payload = conversation("s1", [question, { id: "a1", role: "assistant", text: "很长的最新回答" }]);
  read.mockResolvedValue(payload);
  await render(<SessionDetail session={session("s1")} announce={() => undefined} />);
  const log = container.querySelector<HTMLDivElement>(".conversation")!;
  // Let the initial "settle at the bottom" frame run first; on a slow machine it lands later.
  await act(async () => { await new Promise(done => requestAnimationFrame(done)); });
  Object.defineProperty(log, "scrollHeight", { value: 1600, configurable: true });
  Object.defineProperty(log, "clientHeight", { value: 300, configurable: true });
  expect(answers()[0].classList.contains("expanded")).toBe(true);
  // Scrolling up past the 70px threshold pauses following without collapsing the newest answer.
  log.scrollTop = 900;
  await act(async () => log.dispatchEvent(new Event("scroll")));
  expect(answers()[0].classList.contains("expanded")).toBe(true);
  expect(container.querySelector(".conversation-latest")).not.toBeNull();
  // Scrolling back into the bottom threshold resumes following without forcing scrollTop.
  log.scrollTop = 1260;
  await act(async () => log.dispatchEvent(new Event("scroll")));
  expect(container.querySelector(".conversation-latest")).toBeNull();
  expect(log.scrollTop).toBe(1260);
  // An unchanged reload snapshot does not yank scrollTop back to scrollHeight.
  read.mockResolvedValue(structuredClone(payload));
  await render(<SessionDetail session={session("s1")} announce={() => undefined} reload={1} />);
  expect(log.scrollTop).toBe(1260);
});

test("ADR0503 expanded overflowing messages offer a quick-collapse button in the header", async () => {
  read.mockResolvedValue(conversation("s1", [question, { id: "a1", role: "assistant", text: "第一行\n".repeat(40) }]));
  await render(<SessionDetail session={session("s1")} announce={() => undefined} />);
  const body = answers()[0];
  Object.defineProperty(body, "scrollHeight", { value: 900, configurable: true });
  Object.defineProperty(body, "clientHeight", { value: 180, configurable: true });
  await act(async () => window.dispatchEvent(new Event("resize")));
  const quickCollapse = container.querySelector<HTMLButtonElement>(".message-collapse-quick");
  expect(quickCollapse).not.toBeNull();
  expect(quickCollapse?.getAttribute("aria-label")).toBe("快捷收起");
  expect(body.classList.contains("expanded")).toBe(true);
  await act(async () => quickCollapse!.click());
  expect(body.classList.contains("expanded")).toBe(false);
  expect(container.querySelector(".message-collapse-quick")).toBeNull();
});

const inProgress = (messages: Parameters<typeof conversation>[1]): ConversationRead => {
  const value = conversation("s1", messages);
  return { ...value, conversation: { ...value.conversation, status: "in_progress" } };
};
const replying = () => container.querySelector(".conversation > .conversation-replying:last-child");

test("M11-T152 the record ends with a moving replying line until the reply finishes", async () => {
  read.mockResolvedValue(inProgress([question]));
  await render(<SessionDetail session={session("s1")} announce={() => undefined} />);
  expect(replying()?.textContent).toContain("正在回复…");
  expect(replying()?.querySelectorAll(".reply-status-dots i")).toHaveLength(3);
  // Text written so far does not look like the finished answer.
  read.mockResolvedValue(inProgress([question, { id: "a1", role: "assistant", text: "先看一下" }]));
  await render(<SessionDetail session={session("s1")} announce={() => undefined} reload={1} />);
  expect(container.textContent).toContain("先看一下");
  expect(replying()).not.toBeNull();
  read.mockResolvedValue(conversation("s1", [question, { id: "a1", role: "assistant", text: "先看一下" }]));
  await render(<SessionDetail session={session("s1")} announce={() => undefined} reload={2} />);
  expect(replying()).toBeNull();
});

test("M11-T152 a stale session or failed read never claims a live reply", async () => {
  read.mockResolvedValue(inProgress([question]));
  await render(<SessionDetail session={{ ...session("s1"), stale: true }} announce={() => undefined} />);
  expect(replying()).toBeNull();
  await render(<SessionDetail session={session("s1")} announce={() => undefined} />);
  expect(replying()).not.toBeNull();
  read.mockRejectedValue(new Error("service unavailable"));
  await render(<SessionDetail session={session("s1")} announce={() => undefined} reload={1} />);
  expect(container.textContent).toContain(question.text);
  expect(replying()).toBeNull();
});

test("M11-T152 the record refreshes every 2s while replying and every 5s otherwise", async () => {
  vi.useFakeTimers();
  try {
    const advance = (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });
    read.mockResolvedValue(inProgress([question]));
    await act(async () => root.render(<SessionDetail session={session("s1")} announce={() => undefined} />));
    await advance(0);
    expect(read).toHaveBeenCalledTimes(1);
    read.mockResolvedValue(conversation("s1", [question]));
    await advance(2000);
    expect(read).toHaveBeenCalledTimes(2);
    await advance(4900);
    expect(read).toHaveBeenCalledTimes(2);
    await advance(100);
    expect(read).toHaveBeenCalledTimes(3);
  } finally { vi.useRealTimers(); }
});
