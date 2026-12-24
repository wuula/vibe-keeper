// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { NewSessionButton } from "./NewSessionButton";
vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
const copied = vi.hoisted(() => vi.fn());
vi.mock("../../lib/clipboard", () => ({ writeClipboardText: copied }));
(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
const rpc = vi.mocked(invoke);
const command = "curl -fsSL https://claude.ai/install.sh | bash";
let root: Root; let container: HTMLDivElement; let installed = false;
beforeEach(() => {
  HTMLDialogElement.prototype.showModal = function () { this.open = true; }; HTMLDialogElement.prototype.close = function () { this.open = false; };
  localStorage.clear(); sessionStorage.clear(); installed = false; copied.mockResolvedValue(undefined);
  container = document.createElement("div"); document.body.append(container); root = createRoot(container);
  rpc.mockImplementation(async (name, args: any) => {
    if (name === "project_list") return { recent_only: true, revision: 0, projects: [], tools: [installed ? { tool: "claude", available: true } : { tool: "claude", available: false, install_command: command }], model_configs: [] };
    if (name === "workspace_shell_launch") return { operation_id: args.request.operation_id, state: "failed", error: "launch_failed", terminal: null };
    throw new Error(`unexpected ${name}`);
  });
});
afterEach(async () => { await act(async () => root.unmount()); container.remove(); vi.resetAllMocks(); });
const button = (label: string) => [...document.querySelectorAll("button")].find(b => (b.getAttribute("aria-label") ?? b.textContent) === label);
const render = (directory: string) => act(async () => root.render(<NewSessionButton openRequest={{ sequence: 1, preset: { directory } as any }} onCreated={() => undefined} announce={() => undefined} onEmbedded={() => undefined} />));

test("ADR0567: installing copies the command and opens only a plain shell", async () => {
  await render("/synthetic/work");
  expect(document.body.textContent).toContain(command);
  await act(async () => button("在终端中安装 Claude Code")!.click());
  expect(copied).toHaveBeenCalledWith(command);
  const launches = rpc.mock.calls.filter(call => call[0] !== "project_list");
  expect(launches).toEqual([["workspace_shell_launch", { request: { operation_id: expect.any(String), directory: "/synthetic/work" } }]]);
});
test("ADR0567: a failed copy opens nothing", async () => {
  copied.mockRejectedValue(new Error("denied"));
  await render("/synthetic/work");
  await act(async () => button("在终端中安装 Claude Code")!.click());
  expect(rpc.mock.calls.every(call => call[0] === "project_list")).toBe(true);
});
test("ADR0567: without a directory only copying is offered, and a recheck enables the new tool", async () => {
  await render("");
  expect(button("在终端中安装 Claude Code")!.disabled).toBe(true);
  expect(button("复制 Claude Code 安装命令")!.disabled).toBe(false);
  installed = true;
  await act(async () => button("重新检测")!.click());
  expect(document.querySelector("section.tool-install")).toBeNull();
  expect([...document.querySelector<HTMLSelectElement>('select[aria-label="AI 工具"]')!.options].find(o => o.value === "claude")!.disabled).toBe(false);
});
