// @vitest-environment jsdom
import { act, StrictMode } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { configurePiIntegration, loadPiIntegration, type PiIntegrationStatus } from "../../lib/bridge";
import { ExternalPiBanner, PiIntegrationRow, piManualCommands } from "./ExternalPiIntegration";

vi.mock("../../lib/bridge", () => ({
  isTauri: true,
  loadPiIntegration: vi.fn(),
  configurePiIntegration: vi.fn(),
}));
(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const status = (state: PiIntegrationStatus["state"], extra: Partial<PiIntegrationStatus> = {}): PiIntegrationStatus => ({
  home: "/Users/me/.pi/agent", extension_path: "/Users/me/.pi/agent/extensions/vibe-keeper.ts",
  manual_source: "/Users/me/Library/Application Support/vibe/pi-launch-extension/vibe-keeper-global.ts",
  state, unintegrated_processes: 0, error: null, ...extra,
});

let container: HTMLDivElement;
let root: Root;
beforeEach(() => { container = document.createElement("div"); document.body.appendChild(container); root = createRoot(container); localStorage.clear(); });
afterEach(async () => { await act(async () => root.unmount()); container.remove(); vi.clearAllMocks(); });
const render = (node: React.ReactNode) => act(async () => root.render(node));
const button = (name: string) => [...container.querySelectorAll("button")].find(item => item.textContent === name || item.getAttribute("aria-label") === name);
const click = (name: string) => act(async () => { button(name)!.click(); });
const toggle = () => container.querySelector<HTMLButtonElement>('button[role="switch"]')!;

test("manual steps quote paths for POSIX shells and PowerShell", () => {
  expect(piManualCommands(status("conflict"))).toBe(
    "mkdir -p '/Users/me/.pi/agent/extensions'\ncp '/Users/me/Library/Application Support/vibe/pi-launch-extension/vibe-keeper-global.ts' '/Users/me/.pi/agent/extensions/vibe-keeper.ts'",
  );
  expect(piManualCommands(status("conflict", { extension_path: "/it's/extensions/vibe-keeper.ts", manual_source: "/s.ts" }))).toBe(
    "mkdir -p '/it'\\''s/extensions'\ncp '/s.ts' '/it'\\''s/extensions/vibe-keeper.ts'",
  );
  expect(piManualCommands(status("conflict", { extension_path: "C:\\Users\\me\\.pi\\agent\\extensions\\vibe-keeper.ts", manual_source: "C:\\v\\g.ts" }))).toBe(
    "New-Item -ItemType Directory -Force -Path 'C:\\Users\\me\\.pi\\agent\\extensions' | Out-Null\nCopy-Item -LiteralPath 'C:\\v\\g.ts' -Destination 'C:\\Users\\me\\.pi\\agent\\extensions\\vibe-keeper.ts'",
  );
  expect(piManualCommands(status("unavailable", { manual_source: null }))).toBeNull();
});

test("settings row is off by default and only the user's toggle writes the extension", async () => {
  vi.mocked(loadPiIntegration).mockResolvedValue(status("not_installed"));
  vi.mocked(configurePiIntegration).mockResolvedValue(status("installed"));
  await render(<PiIntegrationRow busy={false} />);
  expect(toggle().getAttribute("aria-checked")).toBe("false");
  expect(container.textContent).toContain("已关闭");
  // ADR0502: where the file goes is explained behind the row's ⓘ; focusing it opens the tooltip.
  expect(container.textContent).not.toContain("/Users/me/.pi/agent/extensions/vibe-keeper.ts");
  await act(async () => (container.querySelector('[aria-label="外部终端接入说明"]') as HTMLElement).focus());
  expect(document.querySelector('[role="tooltip"]')?.textContent).toContain("/Users/me/.pi/agent/extensions/vibe-keeper.ts");
  expect(configurePiIntegration).not.toHaveBeenCalled();
  await act(async () => toggle().click());
  expect(configurePiIntegration).toHaveBeenCalledWith(true);
  expect(toggle().getAttribute("aria-checked")).toBe("true");
  expect(container.textContent).toContain("已启用");
});

test("a failed install explains why and offers the copyable manual commands", async () => {
  vi.mocked(loadPiIntegration).mockResolvedValue(status("not_installed"));
  vi.mocked(configurePiIntegration).mockResolvedValue(status("not_installed", { error: "permission_denied" }));
  await render(<PiIntegrationRow busy={false} />);
  await act(async () => toggle().click());
  expect(container.textContent).toContain("自动安装未完成：没有写入 pi 扩展目录的权限。");
  expect(container.querySelector("pre")?.textContent).toContain("cp '/Users/me/Library/Application Support/vibe/pi-launch-extension/vibe-keeper-global.ts'");
  expect(container.textContent).toContain("/reload");
  // ADR0468: the manual commands carry an icon copy button with a hover hint.
  expect(button("复制命令")?.getAttribute("title")).toBe("复制命令");
  // A foreign file is reported, and the switch cannot overwrite it.
  vi.mocked(loadPiIntegration).mockResolvedValue(status("conflict"));
  await click("重新读取 pi 接入状态");
  expect(container.textContent).toContain("不是 Vibe Keeper 写入的");
  expect(toggle().disabled).toBe(true);
});

test("banner appears only for unintegrated pi, confirms before enabling, then asks for /reload", async () => {
  vi.mocked(loadPiIntegration).mockResolvedValue(status("not_installed", { unintegrated_processes: 0 }));
  await render(<ExternalPiBanner />);
  expect(container.textContent).toBe("");
  await act(async () => root.unmount());
  root = createRoot(container);
  vi.mocked(loadPiIntegration).mockResolvedValue(status("not_installed", { unintegrated_processes: 2 }));
  vi.mocked(configurePiIntegration).mockResolvedValue(status("installed", { unintegrated_processes: 2 }));
  await render(<ExternalPiBanner />);
  expect(container.textContent).toContain("检测到 2 个在外部终端运行的 pi 尚未接入");
  await click("开启外部终端中的 pi 接入");
  expect(configurePiIntegration).not.toHaveBeenCalled();
  expect(container.textContent).toContain("影响所有外部启动、有界面的 pi");
  await click("确认开启");
  expect(configurePiIntegration).toHaveBeenCalledWith(true);
  expect(container.textContent).toContain("/reload");
  await click("不再提示");
  expect(container.textContent).toBe("");
  expect(localStorage.getItem("vibe-keeper.external-pi-hint.dismissed")).toBe("1");
});

test("banner shows the manual steps when enabling fails", async () => {
  vi.mocked(loadPiIntegration).mockResolvedValue(status("not_installed", { unintegrated_processes: 1 }));
  vi.mocked(configurePiIntegration).mockResolvedValue(status("conflict", { unintegrated_processes: 1 }));
  await render(<ExternalPiBanner />);
  await click("开启外部终端中的 pi 接入");
  await click("确认开启");
  expect(container.textContent).toContain("自动安装未完成");
  expect(container.querySelector("pre")).not.toBeNull();
});

test("ADR0418: StrictMode mount shares one in-flight read and manual reload fetches fresh status", async () => {
  let resolveRead!: (value: PiIntegrationStatus) => void;
  vi.mocked(loadPiIntegration).mockImplementationOnce(() => new Promise<PiIntegrationStatus>(resolve => { resolveRead = resolve; }));
  await render(<StrictMode><PiIntegrationRow busy={false} /></StrictMode>);
  expect(loadPiIntegration).toHaveBeenCalledTimes(1);
  await act(async () => { resolveRead(status("installed")); });
  expect(container.textContent).toContain("已启用");
  expect(toggle().getAttribute("aria-checked")).toBe("true");
  vi.mocked(loadPiIntegration).mockResolvedValueOnce(status("not_installed"));
  await click("重新读取 pi 接入状态");
  expect(loadPiIntegration).toHaveBeenCalledTimes(2);
  expect(container.textContent).toContain("已关闭");
});
