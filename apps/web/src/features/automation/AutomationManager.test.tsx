// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";

const invoke = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({ invoke: (...args: unknown[]) => invoke(...args) }));
vi.mock("../../lib/bridge", () => ({ isTauri: true }));

import { AutomationManager } from "./AutomationManager";
import type { AutomationSummary } from "./automation";
import type { SessionSummary } from "../../lib/model";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const session = "claude:f467943f58d6:a85d45fe-ff05-4166-982c-c142ff0fda61";
const task = (id: string, schedule: AutomationSummary["schedule"], state: AutomationSummary["state"] = "observing"): AutomationSummary => ({
  id, session_id: session, schedule, max_sends: null, revision: 1, enabled: true, state, next_due_at_ms: null, sent_count: 0, pause_reason: state === "paused" ? "outcome_unknown" : null, last_execution: null,
});

let container: HTMLDivElement;
let root: Root;
beforeEach(() => { container = document.createElement("div"); document.body.appendChild(container); root = createRoot(container); });
afterEach(async () => { await act(async () => root.unmount()); container.remove(); vi.clearAllMocks(); });

const other = "codex:f467943f58d6:019a0000-0000-7000-8000-000000000001";
const external = { id: other, tool: "codex", name: "外部 Codex", project: "/tmp/p", status: "idle", guardEnabled: false, guardAttempt: 0, updatedLabel: "", preview: "" } as SessionSummary;

test("ADR0506/ADR0511: every task of every session is listed with its target and its actions", async () => {
  invoke.mockImplementation(async (command: string) => {
    if (command === "automation_list") return { tasks: [task("iv", { kind: "interval", start_at_ms: 0, every_ms: 3_600_000 }), task("once", { kind: "once", at_ms: 4_102_444_800_000 }, "paused"), { ...task("ext", { kind: "interval", start_at_ms: 0, every_ms: 60_000 }), session_id: other }, { ...task("gone", { kind: "interval", start_at_ms: 0, every_ms: 60_000 }), session_id: "claude:x:deadbeef-0000-4000-8000-00000000abcd" }] };
    throw new Error(command);
  });
  await act(async () => root.render(<AutomationManager sessions={[external]} terminals={[{ key: "t:g", sessionId: session, tool: "claude", name: "工作终端", directory: "/tmp/w" }]} />));
  await act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)); });
  const [interval, paused, ext, gone] = [...container.querySelectorAll(".automation-task")];
  const buttons = (node: Element) => [...node.querySelectorAll("button")].map((button) => button.textContent);
  expect(container.textContent).not.toContain("由全局设置");
  expect(buttons(interval)).toEqual(["编辑与记录", "暂停任务", "删除任务"]);
  expect(buttons(paused)).toEqual(["编辑与记录", "复核恢复", "删除任务"]);
  expect(interval.querySelector(".automation-task-target")!.textContent).toBe("Claude Code · 工作终端 · 内置终端");
  expect(ext.querySelector(".automation-task-target")!.textContent).toBe("Codex · 外部 Codex · 外部终端");
  expect(gone.querySelector(".automation-task-target")!.textContent).toBe("会话已消失 · 0000abcd");
});

test("ADR0511: a new task is saved from the dialog itself and returns to the list", async () => {
  const saved: unknown[] = [];
  invoke.mockImplementation(async (command: string, args: Record<string, unknown>) => {
    if (command === "automation_list") return { tasks: [] };
    if (command === "automation_targets") return { unavailable_reason: null, builtin: { terminal_id: "11111111-1111-4111-8111-111111111111", host_generation: "22222222-2222-4222-8222-222222222222", process: { process_id: 1, started_at: "1" } } };
    if (command === "automation_save") { saved.push(args); return {}; }
    throw new Error(command);
  });
  await act(async () => root.render(<AutomationManager sessions={[]} terminals={[{ key: "t:g", sessionId: session, tool: "claude", name: "工作终端", directory: "/tmp/w" }]} />));
  await act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)); });
  expect(container.textContent).toContain("还没有定时任务。");
  await act(async () => { [...container.querySelectorAll("button")].find((button) => button.textContent === "新建定时任务")!.click(); });
  const select = container.querySelector<HTMLSelectElement>('select[aria-label="目标内置终端"]')!;
  await act(async () => { select.value = session; select.dispatchEvent(new Event("change", { bubbles: true })); });
  await act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)); });
  const area = container.querySelector<HTMLTextAreaElement>('textarea[aria-label="自动发送的消息"]')!;
  await act(async () => { Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(area, "继续"); area.dispatchEvent(new Event("input", { bubbles: true })); });
  await act(async () => { container.querySelector("form")!.requestSubmit(); });
  await act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)); });
  expect(saved).toHaveLength(1);
  expect((saved[0] as { config: { session_id: string } }).config.session_id).toBe(session);
  expect(container.querySelector("form")).toBeNull();
});
