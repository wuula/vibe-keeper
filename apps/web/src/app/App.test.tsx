import { renderToStaticMarkup } from "react-dom/server";
import { afterAll, beforeAll, describe, expect, it, vi } from "vitest";
import { App, settingsShortcutLabel } from "./App";
import { AccessPage } from "../features/access/AccessPage";
import { browserPreview, capability } from "../lib/model";
import { GuardForm } from "../features/sessions/SessionsPage";
import { entryScriptPath } from "../features/remote/remote";
import { RemoteSessions } from "../features/remote/RemoteSessions";

describe("App", () => {
  // Node exposes the host language through `navigator`; these assertions use the Chinese source text.
  beforeAll(() => { vi.stubGlobal("navigator", { language: "zh-CN", languages: ["zh-CN"], userAgent: "", platform: "" }); });
  afterAll(() => { vi.unstubAllGlobals(); });

  it("renders the product workspace with guarded sessions", () => {
    const html = renderToStaticMarkup(<App />);
    expect(html).toContain("AI 会话");
    expect(html).toContain('aria-label="会话列表操作"');
    expect(html).toContain("远程连接");
    expect(html).toContain("全局设置");
    expect(html).not.toContain(">新建终端<");
    expect(html).not.toContain("待关注");
  });

  it("uses platform-specific settings shortcuts", () => {
    expect(settingsShortcutLabel("macos")).toBe("⌘,");
    expect(settingsShortcutLabel("windows")).toBe("Ctrl+,");
  });

  it("derives controls from explicit capability state", () => {
    const snapshot = browserPreview();
    expect(capability(snapshot, "terminal.shared_input_v1")?.available).toBe(true);
    expect(capability(snapshot, "remote.access_v1")).toMatchObject({
      available: false,
      reason: "policy_disabled",
    });
    expect(snapshot.sessions).toContainEqual(
      expect.objectContaining({
        name: "WezTerm · 未适配终端",
      }),
    );
  });

  it("keeps an unadapted terminal visible with read-only guidance", () => {
    const html = renderToStaticMarkup(<App />);
    expect(html).toContain("WezTerm · 未适配终端");
  });

  it("does not present browser fixtures as successful native mutations", () => {
    const html = renderToStaticMarkup(<App />);
    expect(html).not.toContain("演示模式");
    expect(html).toContain("disabled");
  });

  it("opens details only when selected, keeping the complete list as the default", () => {
    const html = renderToStaticMarkup(<App />);
    expect(html).not.toContain('class="detail-pane"');
    // ADR0427: the single-layer workbench lists sessions in its right column by default.
    expect(html).toContain('class="session-workbench');
    expect(html).toMatch(/class="[^"]*\bsession-open\b/);
    expect(html).not.toContain('aria-label="查看对话"');
  });
  it("keeps guard actions in the row context menu, closed by default", () => {
    const html = renderToStaticMarkup(<App />);
    // M11-T74: the row context menu renders its actions on open; mini-window/native-workspace specs click them.
    expect(html).toMatch(/class="[^"]*\bcompact-session-row\b/);
    expect(html).not.toContain("开启守护");
    expect(html).not.toContain("关闭守护");
    expect(html).not.toContain('class="modal"');
    expect(html).not.toContain("默认续接文字");
  });

  it.each(["codex", "claude"] as const)("configures native %s guard without an external window target", (tool) => {
    const snapshot = browserPreview();
    const session = { ...snapshot.sessions[0], tool, guardEnabled: false };
    const html = renderToStaticMarkup(
      <GuardForm
        session={session}
        snapshot={snapshot}
        settings={{ retryDelayMs: 1000, maxAttempts: 3, guardContinuation: "继续" }}
        mutate={async () => true}
        busy={false}
        onClose={() => undefined}
      />,
    );
    expect(html).toContain("续接语句说明");
    expect(html).toContain("重试规则说明");
    expect(html).toContain("保存配置");
    expect(html).toContain("本会话续接语句");
    expect(html).not.toContain("守护 continuation");
    expect(html).not.toContain("选择守护窗口");
  });

  it("requires the main switch to confirm a legacy Tailscale intent without an address", () => {
    const snapshot = { ...browserPreview(), remoteTailscaleEnabled: true, remoteTailscaleUrl: undefined };
    const html = renderToStaticMarkup(
      <AccessPage snapshot={snapshot} mutate={async () => true} busy={false} announce={() => undefined} />,
    );
    expect(html).toContain("旧入口待确认");
    expect(html).toContain("开启 Tailscale 访问");
    expect(html).not.toContain("启用 HTTPS");
    expect(html).not.toContain("复制 Tailscale 地址");
  });

  it("marks an HTTPS server entry saved before HTTPS support as inactive until saved again (ADR0385)", () => {
    const render = (upstream?: string) => renderToStaticMarkup(
      <AccessPage snapshot={{ ...browserPreview(), connection: "connected", remoteEnabled: true, remoteExternalOrigin: "https://vibe.example.com", remoteExternalUpstream: upstream }} mutate={async () => true} busy={false} announce={() => undefined} />,
    );
    expect(render()).toContain("HTTPS 入口未生效，升级前保存的入口需重新保存 https://vibe.example.com");
    const live = render("http://127.0.0.1:42832");
    expect(live).toContain("已配置 https://vibe.example.com");
    expect(live).toContain("https://vibe.example.com/remote");
  });

  it("keeps the remote page examples in dialogs instead of the panels", () => {
    const snapshot = { ...browserPreview(), remoteExternalOrigin: "http://vibe.example.com", remoteExternalUpstream: "http://127.0.0.1:42832" };
    const html = renderToStaticMarkup(
      <AccessPage snapshot={snapshot} mutate={async () => true} busy={false} announce={() => undefined} />,
    );
    const upstream = html.indexOf("http://127.0.0.1:42832");
    const entry = html.indexOf("服务器入口地址（HTTP 或 HTTPS，留空可清除）");
    const trigger = html.indexOf("查看配置示例");
    expect(upstream).toBeGreaterThan(-1);
    expect(entry).toBeGreaterThan(upstream);
    expect(trigger).toBeGreaterThan(entry);
    expect(html.match(/查看配置示例/g)).toHaveLength(1);
    expect(html).toContain("连接说明");
    expect(html).not.toContain("ssh -NT");
    expect(html).not.toContain("reverse_proxy");
    expect(html).not.toContain("100.64.0.0/10");
  });

  it("lists remote sessions with a closed action sheet and no desktop-only actions", () => {
    const html = renderToStaticMarkup(
      <RemoteSessions
        sessions={[{
          session_id: "codex:012345abcdef:00000000-0000-4000-8000-000000000001",
          tool: "codex",
          working_directory: "/Users/dev/vibe-keeper",
          preview: "正在验证远程会话契约",
          status: "in_progress",
          actions: { send: true, stop: true, fork: true, guard: true },
          native_turn_id: "turn-1",
        }]}
        refresh={() => undefined}
        announce={() => undefined}
      />,
    );
    expect(html).toContain("vibe-keeper");
    expect(html).toContain("正在验证远程会话契约");
    expect(html).toContain("个会话");
    expect(html).not.toContain("结束进程");
    expect(html).not.toContain("守护");
    // ADR0554: the directory terminal shortcut lives in the sheet; session-project-groups.spec covers it.
    expect(html).toContain('aria-label="会话操作：vibe-keeper"');
    expect(html).not.toContain("以相同配置新建终端");
    expect(html).not.toContain("终端输入");
    expect(html).not.toContain("停止回合");
    expect(html).not.toContain("分支");
  });

  it("identifies the served web build from the remote document entry module", () => {
    expect(entryScriptPath('<!doctype html><script type="module" crossorigin src="/assets/index-DLzcbQfC.js"></script>')).toBe("/assets/index-DLzcbQfC.js");
    expect(entryScriptPath('<script type="module" src="/@vite/client"></script><script type="module" src="/src/main.tsx"></script>')).toBe("/@vite/client");
    expect(entryScriptPath('<script src="/legacy.js"></script>')).toBeNull();
    expect(entryScriptPath("")).toBeNull();
  });

  it("keeps an empty remote session list free of terminal fallbacks", () => {
    const html = renderToStaticMarkup(
      <RemoteSessions sessions={[]} refresh={() => undefined} announce={() => undefined} />,
    );
    expect(html).toContain("没有打开的 AI 会话");
    expect(html).not.toContain("终端");
  });
});
