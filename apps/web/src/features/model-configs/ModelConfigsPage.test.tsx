// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";

const invoke = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({ invoke: (...args: unknown[]) => invoke(...args) }));
vi.mock("../../lib/bridge", () => ({ isTauri: true }));
vi.mock("../remote/remote", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../remote/remote")>();
  return { ...actual, remoteOperationId: () => "00000000-0000-4000-8000-0000000000aa" };
});

import { ModelConfigsPage } from "./ModelConfigsPage";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
const dialogPrototype = HTMLDialogElement.prototype as unknown as { showModal?: () => void; close?: () => void };
if (!dialogPrototype.showModal) dialogPrototype.showModal = function showModal(this: HTMLDialogElement) { this.open = true; };
if (!dialogPrototype.close) dialogPrototype.close = function close(this: HTMLDialogElement) { this.open = false; };

const config = { config_id: "c1", revision: 3, name: "工作配置", tool: "codex" as const, model: "gpt", mode: "simple" as const };

let container: HTMLDivElement;
let root: Root;
beforeEach(() => { container = document.createElement("div"); document.body.appendChild(container); root = createRoot(container); });
afterEach(async () => { await act(async () => root.unmount()); container.remove(); vi.clearAllMocks(); });
const flush = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)); });
const render = async () => { await act(async () => root.render(<ModelConfigsPage />)); await flush(); };
const button = (label: string) => Array.from(container.querySelectorAll("button")).find((element) => element.textContent?.trim() === label || element.textContent?.includes(label));

test("lists saved configurations without any set-default action", async () => {
  invoke.mockResolvedValue({ configs: [config] });
  await render();
  expect(container.textContent).toContain("工作配置");
  expect(button("设为默认")).toBeUndefined();
  expect(button("取消默认")).toBeUndefined();
  expect(container.textContent).not.toContain("新建窗口默认");
  expect(container.textContent).not.toContain("设为默认");
  expect(container.textContent).toContain("这些配置只保存在 Vibe Keeper 内部，不会修改 Codex/Claude 全局配置，也不会影响其他软件。");
});

test("removing a configuration never calls a default or global command", async () => {
  invoke.mockImplementation(async (command: string) => {
    if (command === "model_config_list") return { configs: [config] };
    if (command === "model_config_remove") return { configs: [] };
    throw new Error(command);
  });
  await render();
  await act(async () => { button("删除")?.click(); await new Promise((resolve) => setTimeout(resolve, 0)); });
  await act(async () => { button("确认删除")?.click(); await new Promise((resolve) => setTimeout(resolve, 0)); });
  expect(invoke).toHaveBeenCalledWith("model_config_remove", { request: { config_id: "c1", expected_revision: 3 } });
  const commands = invoke.mock.calls.map(([command]) => command);
  expect(commands.some((command) => command === "model_config_set_default" || command === "model_config_apply_global" || command === "model_config_apply_global_status")).toBe(false);
});
