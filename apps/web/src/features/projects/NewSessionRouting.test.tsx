// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { NewSessionButton } from "./NewSessionButton";
vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
const rpc = vi.mocked(invoke);
let root: Root; let container: HTMLDivElement;
beforeEach(() => {
  HTMLDialogElement.prototype.showModal = function () { this.open = true; }; HTMLDialogElement.prototype.close = function () { this.open = false; };
  localStorage.clear(); sessionStorage.clear();
  container = document.createElement("div"); document.body.append(container); root = createRoot(container);
  rpc.mockImplementation(async (command, args: any) => {
    if (command === "project_list") return { recent_only: true, revision: 0, projects: [], tools: [{ tool: "codex", available: true }, { tool: "claude", available: true }], model_configs: [] };
    if (command === "workspace_launch") return { operation_id: args.request.operation_id, state: "failed", error: "tool_unavailable", terminal: null };
    throw new Error(`unexpected ${command}`);
  });
});
afterEach(async () => { await act(async () => root.unmount()); container.remove(); vi.resetAllMocks(); });
for (const tool of ["codex", "claude"] as const) {
  test(`${tool} uses native blank launch and never exposes or reads the retired route catalog`, async () => {
    await act(async () => root.render(<NewSessionButton openRequest={{ sequence: 1, preset: { tool, directory: "/synthetic/work" } }} onCreated={() => undefined} announce={() => undefined} onEmbedded={() => undefined} />));
    expect(document.body.textContent).not.toContain("启用配置切换");
    expect(document.body.textContent).not.toContain("模型组");
    const submit = [...document.querySelectorAll("button")].find(b => b.getAttribute("aria-label") === "在内置终端创建")!;
    await act(async () => submit.click());
    expect(rpc.mock.calls.filter(c => c[0] === "workspace_launch")).toHaveLength(1);
    expect((rpc.mock.calls.find(c => c[0] === "workspace_launch")![1] as any).request).toEqual({ operation_id: expect.any(String), directory: "/synthetic/work", tool });
    expect(rpc.mock.calls.some(c => c[0].startsWith("model_routing") || c[0].startsWith("continuation"))).toBe(false);
  });
}
test("refresh recovery remains available with the default shell and no advertised capability", async () => {
  sessionStorage.setItem("vibe.continuation.operation", crypto.randomUUID());
  await act(async () => root.render(<NewSessionButton openRequest={{ sequence: 1 }} onCreated={() => undefined} announce={() => undefined} />));
  expect(document.body.textContent).toContain("查询启动结果");
  expect(rpc.mock.calls.some(c => c[0].startsWith("continuation"))).toBe(false);
});
test("ADR0388/ADR0403: Antigravity CLI launches with native config and offers text handoff", async () => {
  rpc.mockImplementation(async (command, args: any) => {
    if (command === "project_list") return { recent_only: true, revision: 0, projects: [], tools: [{ tool: "codex", available: false }, { tool: "claude", available: true }, { tool: "antigravity", available: true }, { tool: "pi", available: false }], model_configs: [{ config_id: "c1", revision: 1, tool: "claude", name: "Claude saved", model: null }] };
    if (command === "workspace_launch") return { operation_id: args.request.operation_id, state: "failed", error: "tool_unavailable", terminal: null };
    throw new Error(`unexpected ${command}`);
  });
  await act(async () => root.render(<NewSessionButton continuationAvailable openRequest={{ sequence: 1, preset: { tool: "antigravity", directory: "/synthetic/work" } }} onCreated={() => undefined} announce={() => undefined} onEmbedded={() => undefined} />));
  const select = document.querySelector<HTMLSelectElement>('select[aria-label="AI 工具"]')!;
  const options = [...select.options].map(o => [o.value, o.disabled, o.textContent]);
  expect(options).toEqual([["shell", false, "普通 Shell（不启动 AI）"], ["codex", true, "Codex（未安装或不可用）"], ["claude", false, "Claude"], ["antigravity", false, "Antigravity CLI"], ["pi", true, "pi（未安装或不可用）"]]);
  expect(select.value).toBe("antigravity");
  // ADR0533: capability checklists no longer appear in the form.
  expect(document.body.textContent).not.toContain("手机发送");
  expect(document.body.textContent).not.toContain("Claude saved");
  expect(document.body.textContent).toContain("上下文与兼容选择");
  const submit = [...document.querySelectorAll("button")].find(b => b.getAttribute("aria-label") === "在内置终端创建")!;
  await act(async () => submit.click());
  expect((rpc.mock.calls.find(c => c[0] === "workspace_launch")![1] as any).request).toEqual({ operation_id: expect.any(String), directory: "/synthetic/work", tool: "antigravity" });
});
test("ADR0391/ADR0533: pi offers context handoff without a capability checklist", async () => {
  rpc.mockImplementation(async (command) => {
    if (command === "project_list") return { recent_only: true, revision: 0, projects: [], tools: [{ tool: "pi", available: true }], model_configs: [] };
    throw new Error(`unexpected ${command}`);
  });
  await act(async () => root.render(<NewSessionButton continuationAvailable openRequest={{ sequence: 1, preset: { tool: "pi", directory: "/synthetic/work" } }} onCreated={() => undefined} announce={() => undefined} onEmbedded={() => undefined} />));
  expect(document.querySelector<HTMLSelectElement>('select[aria-label="AI 工具"]')!.value).toBe("pi");
  expect(document.body.textContent).not.toContain("手机发送");
  expect(document.body.textContent).toContain("上下文与兼容选择");
});
