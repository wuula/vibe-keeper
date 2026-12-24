// @vitest-environment jsdom
import { act, StrictMode } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { configureAgyIntegration, loadAgyIntegration, type AgyIntegrationStatus } from "../../lib/bridge";
import { AgyIntegrationRow, ExternalAgyBanner, agyManualCommands } from "./ExternalAgyIntegration";

vi.mock("../../lib/bridge", () => ({
  isTauri: true,
  loadAgyIntegration: vi.fn(),
  configureAgyIntegration: vi.fn(),
}));
(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const status = (state: AgyIntegrationStatus["state"], extra: Partial<AgyIntegrationStatus> = {}): AgyIntegrationStatus => ({
  plugin_path: "/Users/me/.gemini/config/plugins/vibe-keeper",
  manual_source: "/Users/me/Library/Application Support/vibe/agy-plugin/vibe-keeper",
  state, error: null, ...extra,
});

let container: HTMLDivElement;
let root: Root;
beforeEach(() => { container = document.createElement("div"); document.body.appendChild(container); root = createRoot(container); });
afterEach(async () => { await act(async () => root.unmount()); container.remove(); vi.clearAllMocks(); });
const render = (node: React.ReactNode) => act(async () => root.render(node));
const toggle = () => container.querySelector<HTMLButtonElement>('button[role="switch"]')!;

test("ADR0402: the manual step quotes the generated plugin source", () => {
  expect(agyManualCommands(status("not_installed"))).toBe("agy plugin install '/Users/me/Library/Application Support/vibe/agy-plugin/vibe-keeper'");
  expect(agyManualCommands(status("not_installed", { manual_source: "/it's" }))).toBe("agy plugin install '/it'\\''s'");
  expect(agyManualCommands(status("unavailable", { manual_source: null }))).toBeNull();
});

test("ADR0402: the row is off by default and only the user's toggle installs the plugin", async () => {
  vi.mocked(loadAgyIntegration).mockResolvedValue(status("not_installed"));
  vi.mocked(configureAgyIntegration).mockResolvedValue(status("installed"));
  await render(<AgyIntegrationRow busy={false} />);
  expect(toggle().getAttribute("aria-checked")).toBe("false");
  expect(container.textContent).toContain("已关闭");
  // ADR0502: where the file goes is explained behind the row's ⓘ; focusing it opens the tooltip.
  expect(container.textContent).not.toContain("/Users/me/.gemini/config/plugins/vibe-keeper");
  await act(async () => (container.querySelector('[aria-label="外部终端接入说明"]') as HTMLElement).focus());
  expect(document.querySelector('[role="tooltip"]')?.textContent).toContain("/Users/me/.gemini/config/plugins/vibe-keeper");
  expect(configureAgyIntegration).not.toHaveBeenCalled();
  await act(async () => toggle().click());
  expect(configureAgyIntegration).toHaveBeenCalledWith(true);
  expect(toggle().getAttribute("aria-checked")).toBe("true");
  expect(container.textContent).toContain("已启用");
});

test("ADR0402: a failed install explains why with the manual command; a foreign plugin offers none", async () => {
  vi.mocked(loadAgyIntegration).mockResolvedValue(status("not_installed"));
  vi.mocked(configureAgyIntegration).mockResolvedValue(status("not_installed", { error: "command_failed" }));
  await render(<AgyIntegrationRow busy={false} />);
  await act(async () => toggle().click());
  expect(container.textContent).toContain("agy plugin 命令没有成功完成");
  expect(container.querySelector('pre[aria-label="手动安装命令"]')?.textContent).toContain("agy plugin install");
  await act(async () => root.unmount());
  root = createRoot(container);
  vi.mocked(loadAgyIntegration).mockResolvedValue(status("conflict"));
  await render(<AgyIntegrationRow busy={false} />);
  expect(container.textContent).toContain("有同名插件冲突");
  expect(container.textContent).toContain("不是 Vibe Keeper 生成的");
  expect(container.querySelector("pre")).toBeNull();
  expect(toggle().disabled).toBe(true);
});

test("ADR0414: external agy banner appears only when unintegrated processes exist and installs after confirmation", async () => {
  localStorage.clear();
  vi.mocked(loadAgyIntegration).mockResolvedValue(status("not_installed", { unintegrated_processes: 0 }));
  await render(<ExternalAgyBanner />);
  expect(container.textContent).toBe("");
  await act(async () => root.unmount());
  root = createRoot(container);

  vi.mocked(loadAgyIntegration).mockResolvedValue(status("not_installed", { unintegrated_processes: 2 }));
  vi.mocked(configureAgyIntegration).mockResolvedValue(status("installed", { unintegrated_processes: 2 }));
  await render(<ExternalAgyBanner />);
  expect(container.textContent).toContain("检测到 2 个在外部终端运行的 Antigravity CLI 尚未接入");
  const open = [...container.querySelectorAll("button")].find(b => b.textContent === "开启外部终端中的 Antigravity CLI 接入")!;
  await act(async () => open.click());
  const confirm = [...container.querySelectorAll("button")].find(b => b.textContent === "确认开启")!;
  await act(async () => confirm.click());
  expect(configureAgyIntegration).toHaveBeenCalledWith(true);
  expect(container.textContent).toContain("已开启外部终端中的 Antigravity CLI 接入");
  const dismiss = [...container.querySelectorAll("button")].find(b => b.textContent === "不再提示")!;
  await act(async () => dismiss.click());
  expect(container.textContent).toBe("");
  expect(localStorage.getItem("vibe-keeper.external-agy-hint.dismissed")).toBe("1");
});

test("ADR0418: StrictMode mount shares one in-flight read and manual reload fetches fresh status", async () => {
  let resolveRead!: (value: AgyIntegrationStatus) => void;
  vi.mocked(loadAgyIntegration).mockImplementationOnce(() => new Promise<AgyIntegrationStatus>(resolve => { resolveRead = resolve; }));
  await render(<StrictMode><AgyIntegrationRow busy={false} /></StrictMode>);
  expect(loadAgyIntegration).toHaveBeenCalledTimes(1);
  await act(async () => { resolveRead(status("installed")); });
  expect(container.textContent).toContain("已启用");
  expect(toggle().getAttribute("aria-checked")).toBe("true");
  vi.mocked(loadAgyIntegration).mockResolvedValueOnce(status("not_installed"));
  const reload = [...container.querySelectorAll("button")].find(b => b.getAttribute("aria-label") === "重新读取 Antigravity CLI 接入状态")!;
  expect(reload.getAttribute("title")).toBe("重新读取 Antigravity CLI 接入状态");
  await act(async () => reload.click());
  expect(loadAgyIntegration).toHaveBeenCalledTimes(2);
  expect(container.textContent).toContain("已关闭");
});
