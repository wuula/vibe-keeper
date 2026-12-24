// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, test } from "vitest";
import type { SessionSummary } from "../../lib/model";
import { SessionStatusButton, sessionStatusItems, worstTone } from "./SessionStatus";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const session = (patch: Partial<SessionSummary> = {}): SessionSummary => ({ id: "s1", tool: "codex", name: "会话", project: "~/project", status: "idle", guardEnabled: false, guardAttempt: 0, updatedLabel: "", preview: "", launchConfig: { source: "saved", config_id: "c1", name: "工作配置", revision: 2 } as SessionSummary["launchConfig"], ...patch });

let container: HTMLDivElement;
let root: Root;
beforeEach(() => { container = document.createElement("div"); document.body.appendChild(container); root = createRoot(container); });
afterEach(async () => { await act(async () => root.unmount()); container.remove(); });

test("ADR0483 lists run state, config and guard for a linked session", () => {
  const items = sessionStatusItems({ tool: "codex", session: session({ status: "working", guardEnabled: true }) });
  expect(items.map(item => [item.label, item.value])).toEqual([["运行状态", "工作中"], ["配置", "工作配置"], ["守护", "已开启"]]);
  // ADR0484: the config row is the session list's short label, without launch details.
  expect(items.find(item => item.key === "config")?.detail).toBeUndefined();
  expect(worstTone(items)).toBe("ok");
});

test("ADR0483 adds rows for abnormal states and the icon takes the most serious tone", () => {
  const items = sessionStatusItems({ tool: "codex", session: session({ status: "failed", configFileState: "changed", guardEnabled: true, guardState: "paused" }) });
  expect(items.map(item => item.key)).toEqual(["status", "config", "config-file", "guard"]);
  expect(items.find(item => item.key === "config-file")?.value).toBe("配置文件已变更");
  expect(worstTone(items)).toBe("danger");
  const offline = sessionStatusItems({ tool: "codex", session: session({ configFileState: "unchanged" }), offline: true });
  expect(offline.find(item => item.key === "config-file")?.value).toBe("无法检测配置");
  expect(offline.at(-1)).toMatchObject({ key: "data", tone: "warning" });
});

test("ADR0483 an unlinked terminal shows its own config and no guard row", () => {
  const items = sessionStatusItems({ tool: null, configName: "本地配置" });
  expect(items.map(item => [item.key, item.value])).toEqual([["status", "尚未关联原生会话"], ["config", "本地配置"]]);
});

test("ADR0483 the status icon opens a list of every state and closes on Escape", async () => {
  const items = sessionStatusItems({ tool: "codex", session: session({ configFileState: "changed" }) });
  await act(async () => root.render(<SessionStatusButton items={items} />));
  const trigger = container.querySelector<HTMLButtonElement>(".session-status-button")!;
  expect(trigger.classList.contains("warning")).toBe(true);
  // ADR0484: no dot for a normal state; only warnings and errors mark the icon.
  const calm = document.createElement("div");
  document.body.appendChild(calm);
  const calmRoot = createRoot(calm);
  await act(async () => calmRoot.render(<SessionStatusButton items={sessionStatusItems({ tool: "codex", session: session({ status: "working", guardEnabled: true }) })} />));
  expect(calm.querySelector(".session-status-button")?.classList.contains("ok")).toBe(true);
  await act(async () => calmRoot.unmount()); calm.remove();
  expect(trigger.getAttribute("aria-expanded")).toBe("false");
  await act(async () => trigger.click());
  const panel = container.querySelector(".session-status-panel")!;
  expect(Array.from(panel.querySelectorAll("dt")).map(node => node.textContent)).toEqual(["运行状态", "配置", "配置文件", "守护"]);
  expect(panel.textContent).toContain("此会话关联的配置文件已修改");
  const escape = new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true });
  await act(async () => { document.body.dispatchEvent(escape); });
  expect(escape.defaultPrevented).toBe(true);
  expect(container.querySelector(".session-status-panel")).toBeNull();
});
