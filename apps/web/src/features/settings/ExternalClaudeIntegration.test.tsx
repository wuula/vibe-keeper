// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { configureClaudeIntegration, loadClaudeIntegration, type ClaudeIntegrationStatus } from "../../lib/bridge";
import type { SessionSummary } from "../../lib/model";
import { CompactSessionRow } from "../sessions/CompactSessionRow";
import { ExternalIntegrationBanner, ExternalIntegrationNotice, isExternalUnintegrated } from "./ExternalClaudeIntegration";

vi.mock("../../lib/bridge", () => ({
  isTauri: true,
  loadClaudeIntegration: vi.fn(),
  configureClaudeIntegration: vi.fn(),
  readConversation: vi.fn(() => new Promise(() => undefined)),
}));
(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const status = (enabled: boolean, revision: number): ClaudeIntegrationStatus => ({ home: "/Users/me/.claude", revision, enabled, configuration: enabled ? "configured" : "missing", helper_available: true, error: null, managed_homes: [] });
const external = (tool: "claude" | "codex" = "claude", reason = "external_integration_disabled"): SessionSummary => ({
  id: "claude:home:1", tool, name: "Claude · project", project: "/project", status: "idle", guardEnabled: false, guardAttempt: 0, updatedLabel: "now", preview: "",
  actions: { send: false, stop: false, fork: false, guard: false, send_unavailable_reason: reason as never },
});

let container: HTMLDivElement;
let root: Root;
beforeEach(() => { container = document.createElement("div"); document.body.appendChild(container); root = createRoot(container); localStorage.clear(); });
afterEach(async () => { await act(async () => root.unmount()); container.remove(); vi.clearAllMocks(); });
const render = (node: React.ReactNode) => act(async () => root.render(node));
const button = (name: string) => [...container.querySelectorAll("button")].find(item => item.textContent === name);
const click = (name: string) => act(async () => { button(name)!.click(); });

test("only a Claude with the external reason counts as un-integrated", () => {
  expect(isExternalUnintegrated(external())).toBe(true);
  expect(isExternalUnintegrated(external("codex"))).toBe(false);
  expect(isExternalUnintegrated(external("claude", "native_input_unavailable"))).toBe(false);
  expect(isExternalUnintegrated({ tool: "claude" })).toBe(false);
  expect(isExternalUnintegrated(null)).toBe(false);
});

test("desktop notice confirms before writing settings and then asks to reopen the session", async () => {
  vi.mocked(loadClaudeIntegration).mockResolvedValue(status(false, 3));
  vi.mocked(configureClaudeIntegration).mockResolvedValue(status(true, 4));
  const enabled = vi.fn();
  await render(<ExternalIntegrationNotice onEnabled={enabled} />);
  expect(container.textContent).toContain("无法使用失败续接、定时消息和远程发送");
  await click("开启外部终端接入");
  expect(configureClaudeIntegration).not.toHaveBeenCalled();
  expect(container.textContent).toContain("~/.claude/settings.json");
  await click("取消");
  expect(container.textContent).not.toContain("~/.claude/settings.json");
  await click("开启外部终端接入");
  await click("确认开启");
  expect(configureClaudeIntegration).toHaveBeenCalledWith("/Users/me/.claude", true, 3);
  expect(container.textContent).toContain("claude --resume");
  expect(enabled).toHaveBeenCalledOnce();
});

test("an unconfirmed enable keeps the prompt and reports failure", async () => {
  vi.mocked(loadClaudeIntegration).mockResolvedValue(status(false, 3));
  vi.mocked(configureClaudeIntegration).mockResolvedValue({ ...status(true, 4), error: "configuration_unavailable" });
  await render(<ExternalIntegrationNotice />);
  await click("开启外部终端接入");
  await click("确认开启");
  expect(container.querySelector("[role=alert]")?.textContent).toContain("开启未确认");
  expect(container.textContent).not.toContain("claude --resume");
});

test("phone notice only explains and never offers the switch", async () => {
  await render(<ExternalIntegrationNotice remote />);
  expect(container.textContent).toContain("请在电脑上的 Vibe Keeper 中开启外部终端接入");
  expect(container.querySelector("button")).toBeNull();
});

test("banner appears for discovered sessions and stays dismissed", async () => {
  await render(<ExternalIntegrationBanner visible={false} />);
  expect(container.textContent).toBe("");
  await render(<ExternalIntegrationBanner visible />);
  expect(button("开启外部终端接入")).toBeTruthy();
  await click("不再提示");
  expect(container.textContent).toBe("");
  await act(async () => root.unmount());
  root = createRoot(container);
  await render(<ExternalIntegrationBanner visible />);
  expect(container.textContent).toBe("");
});

test("session rows mark un-integrated external Claude", async () => {
  const noop = () => undefined;
  for (const session of [external(), external("claude", "session_busy")]) {
    await render(<>
      <CompactSessionRow name="compact" kind="native" session={session} available={false} actions={null} completion={false} refreshKey={0} onOpen={noop} onDragStart={noop} onDragEnd={noop} />
    </>);
    const badges = container.querySelectorAll(".source-badge.unintegrated");
    expect(badges).toHaveLength(isExternalUnintegrated(session) ? 1 : 0);
  }
});
