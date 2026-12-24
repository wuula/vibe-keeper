// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";

const invoke = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({ invoke: (...args: unknown[]) => invoke(...args) }));
vi.mock("../../lib/bridge", () => ({ isTauri: true }));

import { AutomationForm } from "./AutomationForm";
import type { AutomationConfig, AutomationDetail, Targets, TerminalChoice } from "./automation";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const session = "claude:f467943f58d6:a85d45fe-ff05-4166-982c-c142ff0fda61";
const builtin = { terminal_id: "11111111-1111-4111-8111-111111111111", host_generation: "22222222-2222-4222-8222-222222222222", process: { process_id: 4242, started_at: "1794880960" } };

let container: HTMLDivElement;
let root: Root;
beforeEach(() => { container = document.createElement("div"); document.body.appendChild(container); root = createRoot(container); });
afterEach(async () => { await act(async () => root.unmount()); container.remove(); vi.clearAllMocks(); });
const flush = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)); });

async function render(targets: Targets, onSave: (config: AutomationConfig, enabled: boolean) => Promise<void>, detail?: AutomationDetail, sessionId = session) {
  invoke.mockImplementation(async (command: string) => {
    if (command === "automation_targets") return targets;
    throw new Error(command);
  });
  await act(async () => root.render(<AutomationForm sessions={[]} sessionId={sessionId} detail={detail} available busy={false} onCancel={() => undefined} onSave={onSave} />));
  await flush();
}

async function fillAndSave(text: string) {
  const area = container.querySelector<HTMLTextAreaElement>('textarea[aria-label="自动发送的消息"]')!;
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(area, text);
    area.dispatchEvent(new Event("input", { bubbles: true }));
  });
  await act(async () => { container.querySelector<HTMLInputElement>('input[aria-label="启用此任务"]')!.click(); });
  await act(async () => { container.querySelector("form")!.requestSubmit(); });
}
const enableBox = () => container.querySelector<HTMLInputElement>('input[aria-label="启用此任务"]')!;

test("a verified built-in terminal is used automatically and saved", async () => {
  const onSave = vi.fn(async () => undefined);
  await render({ unavailable_reason: null, builtin }, onSave);
  expect(container.textContent).toContain("已核验内置终端。");
  await fillAndSave("built-in scheduled");
  expect(onSave).toHaveBeenCalledTimes(1);
  const [config, enabled] = onSave.mock.calls[0] as unknown as [AutomationConfig, boolean];
  expect(enabled).toBe(true);
  expect(config.builtin_target).toEqual(builtin);
});

test("an external Claude offers no target and cannot be enabled (ADR0508)", async () => {
  await render({ unavailable_reason: "built_in_terminal_required", builtin: null }, vi.fn(async () => undefined));
  expect(container.textContent).toContain("定时消息只支持在 Vibe Keeper 内置终端中运行的会话");
  expect(enableBox().disabled).toBe(true);
});

test("a task paused for its removed pane resumes by saving with the built-in terminal", async () => {
  const onSave = vi.fn(async () => undefined);
  const config: AutomationConfig = { id: "33333333-3333-4333-8333-333333333333", session_id: session, schedule: { kind: "daily", hour: 9, minute: 0, time_zone: "Asia/Shanghai" }, text: "old pane task", max_sends: null, builtin_target: null };
  const detail: AutomationDetail = { config, history: [], summary: { id: config.id, session_id: session, schedule: config.schedule, max_sends: null, revision: 3, enabled: true, state: "paused", next_due_at_ms: null, sent_count: 0, pause_reason: "built_in_terminal_required", last_execution: null } };
  await render({ unavailable_reason: null, builtin }, onSave, detail);
  expect(container.textContent).toContain("核验通过后启用并保存即可恢复");
  expect(container.querySelector('[aria-label="发送到"]')).toBeNull();
  await act(async () => { enableBox().click(); });
  await act(async () => { container.querySelector("form")!.requestSubmit(); });
  const [saved, enabled] = onSave.mock.calls[0] as unknown as [AutomationConfig, boolean];
  expect(enabled).toBe(true);
  expect(saved.builtin_target).toEqual(builtin);
});

const agySession = "antigravity:f467943f58d6:a85d45fe-ff05-4166-982c-c142ff0fda61";

test("agy built-in terminal saves multi-line scheduled messages", async () => {
  const onSave = vi.fn(async () => undefined);
  await render({ unavailable_reason: null, builtin }, onSave, undefined, agySession);
  await fillAndSave("line one\nline two");
  expect(onSave).toHaveBeenCalledTimes(1);
  const [config, enabled] = onSave.mock.calls[0] as unknown as [AutomationConfig, boolean];
  expect(enabled).toBe(true);
  expect(config.text).toBe("line one\nline two");
  expect(config.builtin_target).toEqual(builtin);
});

test("agy outside a built-in terminal shows a warning and prevents enabling", async () => {
  await render({ unavailable_reason: "built_in_terminal_required", builtin: null }, vi.fn(async () => undefined), undefined, agySession);
  expect(container.textContent).toContain("定时消息只支持在 Vibe Keeper 内置终端中运行的会话");
  expect(enableBox().disabled).toBe(true);
});

// ADR0538: Codex and pi keep native input but are offered only inside a built-in terminal.
const codexSession = "codex:f467943f58d6:a85d45fe-ff05-4166-982c-c142ff0fda61";

test("ADR0538: Codex in a built-in terminal saves without a terminal target", async () => {
  const onSave = vi.fn(async () => undefined);
  await render({ unavailable_reason: null, builtin: null }, onSave, undefined, codexSession);
  expect(invoke).toHaveBeenCalledWith("automation_targets", { sessionId: codexSession });
  expect(container.textContent).toContain("已核验内置终端。");
  await fillAndSave("codex scheduled");
  const [config, enabled] = onSave.mock.calls[0] as unknown as [AutomationConfig, boolean];
  expect(enabled).toBe(true);
  expect(config.builtin_target).toBeNull();
});

test("ADR0538: Codex outside a built-in terminal cannot be enabled", async () => {
  await render({ unavailable_reason: "built_in_terminal_required", builtin: null }, vi.fn(async () => undefined), undefined, codexSession);
  expect(container.textContent).toContain("定时消息只支持在 Vibe Keeper 内置终端中运行的会话");
  expect(enableBox().disabled).toBe(true);
});

// ADR0511: a new task chooses an existing built-in terminal or creates one.
const terminal = (sessionId: string | null): TerminalChoice => ({ key: "tid:gen", sessionId, tool: "claude", name: "工作终端", directory: "/tmp/w" });
async function renderNew(terminals: TerminalChoice[], onTerminalOpened = vi.fn()) {
  invoke.mockImplementation(async (command: string) => {
    if (command === "automation_targets") return { unavailable_reason: null, builtin };
    if (command === "workspace_launch") return { operation_id: "op", state: "opened", terminal: { terminal: { terminal_id: "tid", host_generation: "gen", display_name: "Claude", working_directory: "/tmp/w", command: "claude", connected: true, state: "running", revision: 1 }, tool: "claude", context_session_id: null } };
    throw new Error(command);
  });
  const onSave = vi.fn(async () => undefined);
  const view = (list: TerminalChoice[]) => <AutomationForm sessions={[]} terminals={list} onTerminalOpened={onTerminalOpened} available busy={false} onCancel={() => undefined} onSave={onSave} />;
  await act(async () => root.render(view(terminals)));
  await flush();
  return { onSave, rerender: (list: TerminalChoice[]) => act(async () => root.render(view(list))) };
}

test("ADR0511: an existing built-in terminal is chosen; no external-terminal hint (ADR0538)", async () => {
  const { onSave } = await renderNew([terminal(session), terminal(null)]);
  expect(container.textContent).not.toContain("外部终端");
  const select = container.querySelector<HTMLSelectElement>('select[aria-label="目标内置终端"]')!;
  expect(Array.from(select.options).map((option) => option.textContent)).toEqual(["请选择内置终端", "工作终端 · Claude Code · /tmp/w"]);
  await act(async () => { select.value = session; select.dispatchEvent(new Event("change", { bubbles: true })); });
  await flush();
  await fillAndSave("hello");
  const [config] = onSave.mock.calls[0] as unknown as [AutomationConfig, boolean];
  expect(config.session_id).toBe(session);
  expect(config.builtin_target).toEqual(builtin);
});

test("ADR0511: without a running AI terminal the form points to creating one", async () => {
  await renderNew([]);
  expect(container.textContent).toContain("没有正在运行 AI 的内置终端");
});

test("ADR0511: a new built-in terminal is launched, opened and selected once its session appears", async () => {
  localStorage.setItem("vibe.session.recentDirectories", JSON.stringify(["/tmp/w"]));
  const opened = vi.fn();
  const { rerender } = await renderNew([], opened);
  const radio = [...container.querySelectorAll<HTMLInputElement>('input[type="radio"]')][1];
  await act(async () => { radio.click(); });
  const directory = container.querySelector<HTMLSelectElement>('select[aria-label="新终端目录"]')!;
  expect(directory.value).toBe("/tmp/w");
  await act(async () => { [...container.querySelectorAll("button")].find((button) => button.textContent === "新建内置终端")!.click(); });
  await flush();
  expect(invoke).toHaveBeenCalledWith("workspace_launch", { request: expect.objectContaining({ tool: "claude", directory: "/tmp/w" }) });
  expect(opened).toHaveBeenCalledTimes(1);
  expect(container.textContent).toContain("正在等待会话出现");
  await rerender([terminal(session)]);
  await flush();
  expect(container.querySelector<HTMLSelectElement>('select[aria-label="目标内置终端"]')!.value).toBe(session);
});
