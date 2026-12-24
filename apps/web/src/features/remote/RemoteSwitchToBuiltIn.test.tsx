// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { RemoteHttpError, remoteRequest, type RemoteSession } from "./remote";
import { RemoteSwitchToBuiltIn, switchMessage, switchOffered } from "./RemoteSwitchToBuiltIn";

vi.mock("./remote", async (importOriginal) => ({
  ...(await importOriginal<typeof import("./remote")>()),
  remoteRequest: vi.fn(),
  remoteOperationId: vi.fn(() => "op-1"),
}));
(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const request = vi.mocked(remoteRequest);
const session = (tool: RemoteSession["tool"], reason?: string, id = `${tool}:home:1`): RemoteSession => ({
  session_id: id, tool, working_directory: "/project", preview: "", status: "idle",
  actions: { send: false, stop: false, fork: false, guard: false, send_unavailable_reason: reason as never },
});

let container: HTMLDivElement;
let root: Root;
beforeEach(() => {
  // jsdom has no modal dialogs.
  HTMLDialogElement.prototype.showModal ??= function (this: HTMLDialogElement) { this.open = true; };
  HTMLDialogElement.prototype.close ??= function (this: HTMLDialogElement) { this.open = false; };
  container = document.createElement("div"); document.body.appendChild(container); root = createRoot(container);
});
afterEach(async () => { await act(async () => root.unmount()); container.remove(); vi.clearAllMocks(); });
const render = (node: React.ReactNode) => act(async () => root.render(node));
const button = (name: string) => [...document.querySelectorAll("button")].find(item => item.textContent === name);
const click = (name: string) => act(async () => { button(name)!.click(); });
const text = () => container.textContent ?? "";

test("ADR0488 offers the switch only for idle external agy and unintegrated external Claude", () => {
  expect(switchOffered(session("antigravity", "external_terminal"))).toBe(true);
  expect(switchOffered(session("claude", "external_integration_disabled"))).toBe(true);
  expect(switchOffered({ ...session("antigravity", "external_terminal"), stale: true })).toBe(false);
  for (const [tool, reason] of [["antigravity", "native_input_unavailable"], ["antigravity", "session_busy"], ["claude", "native_input_unavailable"], ["claude", "external_terminal"], ["codex", "external_terminal"], ["pi", "native_input_unavailable"]] as const) {
    expect(switchOffered(session(tool, reason))).toBe(false);
  }
});

test("each receipt outcome explains what happened on the computer", () => {
  const status = (state: string, error: string | null = null) => ({ operation_id: "op", state, error }) as never;
  expect(switchMessage(status("opened"))).toContain("已切换");
  expect(switchMessage(status("failed", "terminal_unavailable"))).toContain("没有做任何切换");
  expect(switchMessage(status("failed", "launch_failed"))).toContain("内置终端没能启动");
  expect(switchMessage(status("outcome_unknown", "outcome_unknown"))).toContain("不会自动重试");
});

test("confirmation sends the shown message ID once and refreshes after a switch", async () => {
  const switched = vi.fn();
  request.mockResolvedValueOnce({ operation_id: "op-1", state: "opened", error: null });
  await render(<RemoteSwitchToBuiltIn session={session("antigravity", "external_terminal", "antigravity:a:1")} latestMessageId="step-3" onSwitched={switched} />);
  await click("切换到内置终端");
  expect(request).not.toHaveBeenCalled();
  expect(document.body.textContent).toContain("外部终端输入框里还没发送的文字会丢失");
  await click("确认切换");
  expect(request).toHaveBeenCalledTimes(1);
  expect(request).toHaveBeenCalledWith("/v1/sessions/antigravity%3Aa%3A1/switch-to-built-in", { operation_id: "op-1", expected_latest_message_id: "step-3" });
  expect(switched).toHaveBeenCalledTimes(1);
  expect(text()).toContain("已切换");
});

test("cancelling changes nothing", async () => {
  await render(<RemoteSwitchToBuiltIn session={session("claude", "external_integration_disabled", "claude:a:cancel")} onSwitched={vi.fn()} />);
  await click("切换到内置终端");
  await click("取消");
  expect(request).not.toHaveBeenCalled();
});

test("a known refusal changed nothing and can be tried again with a new operation", async () => {
  request.mockRejectedValueOnce(new RemoteHttpError(409, "interaction_stale"));
  await render(<RemoteSwitchToBuiltIn session={session("claude", "external_integration_disabled", "claude:a:refused")} onSwitched={vi.fn()} />);
  await click("切换到内置终端");
  await click("确认切换");
  expect(text()).toContain("没有做任何切换");
  expect(button("切换到内置终端")).toBeTruthy();
});

test("an unconfirmed switch is only queried afterwards, never submitted again", async () => {
  request.mockRejectedValueOnce(new TypeError("network"));
  const target = session("antigravity", "external_terminal", "antigravity:a:unknown");
  await render(<RemoteSwitchToBuiltIn session={target} onSwitched={vi.fn()} />);
  await click("切换到内置终端");
  await click("确认切换");
  expect(text()).toContain("切换结果未确认");
  // Leaving and reopening the conversation keeps the receipt to query.
  await act(async () => root.unmount());
  root = createRoot(container);
  await render(<RemoteSwitchToBuiltIn session={target} onSwitched={vi.fn()} />);
  request.mockResolvedValueOnce({ operation_id: "op-1", state: "failed", error: "launch_failed" });
  await click("查询切换结果");
  expect(request).toHaveBeenLastCalledWith("/v1/session-launches/op-1");
  expect(request).toHaveBeenCalledTimes(2);
  expect(text()).toContain("内置终端没能启动");
});
