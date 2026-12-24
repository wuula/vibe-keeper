// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { ContinuationPanel } from "./ContinuationPanel";
import { boundedHandoff, type ContinuationPlan, type ContinuationPrepare } from "./continuation";
vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
const rpc = vi.mocked(invoke);
const request: ContinuationPrepare = { source: { session_id: "source-exact", terminal: null }, failure_operation_id: null, tool: "codex", directory: "/work", model_config: null, config_source: null };
const plan: ContinuationPlan = { plan_id: "plan", revision: 0, prepared_at_ms: Date.now(), expires_at_ms: Date.now() + 60_000, source: request.source, modes: [{ mode: "blank", available: true, reason: null }, { mode: "text_handoff", available: true, reason: null }, { mode: "native_fork", available: false, reason: "native_continuation_unavailable" }], preview: { text: "VISIBLE <script>alert(1)</script> 中文 thinking", message_count: 2, bytes: 50, truncated: true, first_message_id: "m1", last_message_id: "m2" } };
let root: Root; let container: HTMLDivElement;
const opened = vi.fn(); const locked = vi.fn(); const copy = vi.fn();
beforeEach(() => {
  sessionStorage.clear(); localStorage.clear();
  container = document.createElement("div"); document.body.append(container); root = createRoot(container);
  Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText: copy } });
  copy.mockResolvedValue(undefined);
  rpc.mockImplementation(async (command, args: any) => {
    if (command === "continuation_prepare") return structuredClone(plan);
    if (command === "continuation_discard") return true;
    if (command === "continuation_launch" || command === "continuation_operation") return { operation_id: args.request.operation_id, state: "opened", mode: "text_handoff", error: null, terminal: null, session_confirmation: { state: "unavailable" } };
    throw new Error(`unexpected ${command}`);
  });
});
afterEach(async () => { await act(async () => root.unmount()); container.remove(); vi.clearAllMocks(); });
const render = (next: ContinuationPrepare = request) => act(async () => root.render(<ContinuationPanel request={next} onOpened={opened} onLock={locked} />));
const click = (label: string) => act(async () => [...container.querySelectorAll("button")].find(b => b.textContent === label)!.click());
const selectText = async () => {
  await act(async () => { const select = container.querySelector("select")!; select.value = "text_handoff"; select.dispatchEvent(new Event("change", { bubbles: true })); });
  await act(async () => container.querySelector<HTMLInputElement>('input[type="checkbox"]')!.click());
};
test("copies the reviewed text before launching once and never sends text through RPC or storage", async () => {
  await render(); await selectText();
  expect(container.querySelector("script")).toBeNull();
  await click("复制交接说明并新开窗口");
  expect(copy).toHaveBeenCalledWith(plan.preview.text);
  const launch = rpc.mock.calls.find(c => c[0] === "continuation_launch")!;
  expect(JSON.stringify(launch)).not.toContain("VISIBLE");
  expect(copy.mock.invocationCallOrder[0]).toBeLessThan(rpc.mock.invocationCallOrder[rpc.mock.calls.indexOf(launch)]);
  expect(JSON.stringify([localStorage, sessionStorage])).not.toContain("VISIBLE");
  expect(opened).toHaveBeenCalledOnce();
});
test("clipboard rejection creates no operation; manual copying requires a second explicit click", async () => {
  copy.mockRejectedValue(new Error("denied"));
  await render(); await selectText(); await click("复制交接说明并新开窗口");
  expect(rpc.mock.calls.some(c => c[0] === "continuation_launch")).toBe(false);
  expect(container.querySelector("textarea")?.value).toBe(plan.preview.text);
  await click("已复制，打开窗口");
  expect(rpc.mock.calls.filter(c => c[0] === "continuation_launch")).toHaveLength(1);
});
test("lost acknowledgement locks launch and queries the original ID even after a target change", async () => {
  await render(); await selectText();
  rpc.mockImplementationOnce(async () => { throw new Error("lost ack"); });
  await click("复制交接说明并新开窗口");
  const launch = rpc.mock.calls.find(c => c[0] === "continuation_launch")![1] as any;
  await render({ ...request, tool: "claude" });
  expect(container.querySelector("textarea")).toBeNull();
  await click("查询启动结果");
  expect(rpc.mock.calls.filter(c => c[0] === "continuation_launch")).toHaveLength(1);
  expect(rpc.mock.calls.find(c => c[0] === "continuation_operation")![1]).toEqual({ request: { operation_id: launch.request.operation_id } });
});
test("a late prepare is discarded and cannot replace a new target's preview or consent", async () => {
  let resolve!: (p: ContinuationPlan) => void;
  rpc.mockImplementationOnce(() => new Promise(yes => { resolve = yes; }));
  await render(); await render({ ...request, tool: "claude" });
  await selectText();
  await act(async () => resolve({ ...plan, plan_id: "late", preview: { ...plan.preview, text: "LATE PRIVATE" } }));
  expect(container.querySelector("textarea")?.value).not.toContain("LATE");
  expect(rpc.mock.calls.some(c => c[0] === "continuation_discard" && (c[1] as any).request.plan_id === "late")).toBe(true);
});
test("changing target invalidates preview and requires fresh context confirmation", async () => {
  await render(); await selectText(); await render({ ...request, directory: "/other" });
  expect(container.querySelector<HTMLInputElement>('input[type="checkbox"]')?.checked).toBe(false);
  expect(rpc.mock.calls.filter(c => c[0] === "continuation_prepare")).toHaveLength(2);
  expect(rpc.mock.calls.some(c => c[0] === "continuation_launch")).toBe(false);
});
test("edited UTF-8 handoff stays within 32KiB without splitting code points", () => {
  const text = boundedHandoff("中🦀".repeat(20_000));
  expect(new TextEncoder().encode(text).length).toBeLessThanOrEqual(32768);
  expect(text).not.toContain("�");
});
test("a pending operation can be recovered after refresh without a source or preview", async () => {
  const id = crypto.randomUUID(); sessionStorage.setItem("vibe.continuation.operation", id);
  await act(async () => root.render(<ContinuationPanel request={null} onOpened={opened} onLock={locked} />));
  expect(rpc.mock.calls.some(c => c[0] === "continuation_prepare")).toBe(false);
  await click("查询启动结果");
  expect((rpc.mock.calls.find(c => c[0] === "continuation_operation")![1] as any).request.operation_id).toBe(id);
  expect(opened).toHaveBeenCalledOnce();
});
test("a late query cannot open a target after the panel is unmounted", async () => {
  const id = crypto.randomUUID(); sessionStorage.setItem("vibe.continuation.operation", id);
  let resolve!: (result: any) => void;
  rpc.mockImplementationOnce(() => new Promise(yes => { resolve = yes; }));
  await render(); await click("查询启动结果");
  await act(async () => root.render(<div />));
  await act(async () => resolve({ operation_id: id, state: "opened", mode: "text_handoff", session_confirmation: { state: "unavailable" } }));
  expect(opened).not.toHaveBeenCalled();
  expect(sessionStorage.getItem("vibe.continuation.operation")).toBe(id);
});
test("a definite launch failure preserves copied text and requires a new preparation", async () => {
  await render(); await selectText();
  rpc.mockImplementationOnce(async () => { throw "launch_preflight_failed"; });
  await click("复制交接说明并新开窗口");
  expect(container.querySelector("textarea")?.value).toBe(plan.preview.text);
  expect(container.textContent).toContain("交接说明已复制。");
  expect(container.textContent).toContain("重新准备交接");
  expect(rpc.mock.calls.filter(c => c[0] === "continuation_launch")).toHaveLength(1);
  expect(locked).toHaveBeenLastCalledWith(false);
});

const renderCompact = (next: ContinuationPrepare | null = request, blank = vi.fn()) => act(async () => root.render(<ContinuationPanel compact request={next} onBlank={blank} onOpened={opened} onLock={locked} />));
const choose = async (mode: string) => {
  if (mode === 'text_handoff') {
    if (![...container.querySelectorAll('button')].some(b => b.textContent === '改用文字交接')) {
      await choose('native_fork'); await click('打开');
    }
    await click('改用文字交接');
    return;
  }
  await act(async () => { const select = container.querySelector('select')!; select.value = mode; select.dispatchEvent(new Event('change', { bubbles: true })); });
};
const nativePlan = () => ({ ...structuredClone(plan), modes: plan.modes.map(m => ({ ...m, available: true })) });
test("compact enters and changes choices without preparing; blank uses the direct launch", async () => {
  const blank = vi.fn(); await renderCompact(request, blank);
  expect([...container.querySelectorAll('option')].map(o => o.value)).toEqual(['blank', 'native_fork']);
  expect(container.textContent).not.toContain('改用文字交接');
  await choose('native_fork'); await choose('blank');
  await renderCompact({ ...request, tool: 'claude' }, blank);
  expect(container.querySelector('select')?.value).toBe('blank');
  expect(rpc).not.toHaveBeenCalled();
  await click('打开'); expect(blank).toHaveBeenCalledOnce(); expect(rpc).not.toHaveBeenCalled();
});
test("compact click prepares once, locks choices, then opens native with distinct progress", async () => {
  let prepare!: (p: ContinuationPlan) => void; let launch!: (value: any) => void;
  rpc.mockImplementation(async (command) => {
    if (command === 'continuation_prepare') return new Promise(yes => { prepare = yes; });
    if (command === 'continuation_launch') return new Promise(yes => { launch = yes; });
    return true;
  });
  await renderCompact(); await choose('native_fork');
  expect(rpc).not.toHaveBeenCalled();
  await act(async () => { const button = [...container.querySelectorAll('button')].find(b => b.textContent === '打开')!; button.click(); button.click(); });
  expect(container.querySelector('[role="status"]')?.textContent).toBe('正在准备上下文…');
  expect(container.querySelector('[role="status"] .loader')).not.toBeNull();
  expect(container.querySelector('select')?.disabled).toBe(true); expect(locked).toHaveBeenLastCalledWith(true);
  expect(rpc.mock.calls.filter(c => c[0] === 'continuation_prepare')).toHaveLength(1);
  await act(async () => prepare(nativePlan()));
  expect(container.querySelector('[role="status"]')?.textContent).toBe('正在打开窗口…');
  const call = rpc.mock.calls.find(c => c[0] === 'continuation_launch')![1] as any;
  expect(call.request).toMatchObject({ mode: 'native_fork', context_share_confirmed: true });
  await act(async () => launch({ operation_id: call.request.operation_id, state: 'opened', mode: 'native_fork', session_confirmation: { state: 'verified', session_id: 'new' } }));
  expect(opened).toHaveBeenCalledOnce();
});
test("compact text click prepares a preview without copying, and expired previews require another review", async () => {
  await renderCompact(); await choose('text_handoff');
  expect(container.querySelector('textarea')?.value).toBe(plan.preview.text); expect(copy).not.toHaveBeenCalled();
  expect(rpc.mock.calls.some(c => c[0] === 'continuation_launch')).toBe(false);
  const future = Date.now() + 120000; const dateNow = vi.spyOn(Date, 'now').mockReturnValue(future);
  rpc.mockImplementationOnce(async () => true);
  rpc.mockImplementationOnce(async () => ({ ...plan, expires_at_ms: future + 60000, preview: { ...plan.preview, text: 'FRESH REVIEW' } }));
  await click('复制并打开');
  expect(copy).not.toHaveBeenCalled(); expect(container.querySelector('textarea')?.value).toBe('FRESH REVIEW');
  await click('复制并打开'); expect(copy).toHaveBeenCalledWith('FRESH REVIEW'); expect(opened).toHaveBeenCalledOnce();
  dateNow.mockRestore();
});
test("compact unavailable native reports a reason after click and never silently launches blank", async () => {
  await renderCompact(); await choose('native_fork'); await click('打开');
  expect(container.textContent).toContain('不支持原生分支');
  expect(container.querySelector('select')?.value).toBe('native_fork');
  expect([...container.querySelectorAll('button')].find(b => b.textContent === '打开')?.disabled).toBe(true);
  await click('打开');
  expect(rpc.mock.calls.filter(c => c[0] === 'continuation_prepare')).toHaveLength(1);
  expect(rpc.mock.calls.some(c => c[0] === 'continuation_launch')).toBe(false);
  expect(locked).toHaveBeenLastCalledWith(false);
  await choose('text_handoff');
  expect([...container.querySelectorAll('button')].find(b => b.textContent === '复制并打开')?.disabled).toBe(false);
  expect(copy).not.toHaveBeenCalled();
  await click('复制并打开');
  expect(copy).toHaveBeenCalledWith(plan.preview.text);
  expect((rpc.mock.calls.find(c => c[0] === 'continuation_launch')![1] as any).request.mode).toBe('text_handoff');
});
test('Claude to Codex explains an unsupported source and requires an explicit choice to open blank', async () => {
  const blank = vi.fn();
  await renderCompact({ ...request, tool: 'codex', source: { ...request.source, session_id: 'claude:home:source' } }, blank);
  await choose('native_fork'); await click('打开');
  expect(container.textContent).toContain('当前来源无法完整导入 Codex');
  expect(container.textContent).not.toContain('此工具或配置目录不支持');
  expect(container.querySelector('select')?.selectedOptions[0].textContent).toBe('携带上下文（不可用）');
  expect([...container.querySelectorAll('button')].find(b => b.textContent === '打开')?.disabled).toBe(true);
  expect(blank).not.toHaveBeenCalled(); expect(copy).not.toHaveBeenCalled();
  expect(rpc.mock.calls.some(c => c[0] === 'continuation_launch')).toBe(false);
  await choose('blank');
  expect(blank).not.toHaveBeenCalled();
  await click('打开'); expect(blank).toHaveBeenCalledOnce();
});

test('Claude to Codex prepares on click and opens the supported native context without copying or sending', async () => {
  const ordinary = rpc.getMockImplementation()!;
  rpc.mockImplementation(async (command, args: any) => command === 'continuation_prepare' ? nativePlan() : ordinary(command, args));
  await renderCompact({ ...request, tool: 'codex', source: { ...request.source, session_id: 'claude:home:source' } });
  await choose('native_fork'); expect(rpc).not.toHaveBeenCalled();
  await click('打开');
  expect(opened).toHaveBeenCalledOnce(); expect(copy).not.toHaveBeenCalled();
  expect((rpc.mock.calls.find(c => c[0] === 'continuation_launch')![1] as any).request).toMatchObject({mode:'native_fork',context_share_confirmed:true});
  expect(rpc.mock.calls.some(c => ['terminal_input','conversation_send'].includes(c[0]))).toBe(false);
});
for (const unmount of [false, true]) test(`compact late preparation cannot launch after ${unmount ? 'unmount' : 'source change'}`, async () => {
  let resolve!: (p: ContinuationPlan) => void;
  rpc.mockImplementationOnce(() => new Promise(yes => { resolve = yes; }));
  await renderCompact(); await choose('native_fork'); await click('打开');
  if (unmount) await act(async () => root.render(<div />));
  else await renderCompact({ ...request, source: { ...request.source, session_id: 'new-source' } });
  await act(async () => resolve({ ...nativePlan(), plan_id: 'late' }));
  expect(rpc.mock.calls.some(c => c[0] === 'continuation_launch')).toBe(false);
  expect(rpc.mock.calls.some(c => c[0] === 'continuation_discard' && (c[1] as any).request.plan_id === 'late')).toBe(true);
  if (!unmount) expect(container.querySelector('select')?.value).toBe('blank');
});

test("compact definite launch failure retries only on a new open click with a fresh plan", async () => {
  rpc.mockImplementation(async (command, args: any) => {
    if (command === 'continuation_prepare') return nativePlan();
    if (command === 'continuation_launch') throw 'launch_preflight_failed';
    if (command === 'continuation_discard') return true;
    throw new Error(`unexpected ${command} ${args}`);
  });
  await renderCompact(); await choose('native_fork'); await click('打开');
  expect(container.textContent).toContain('窗口准备失败');
  expect(container.querySelector('select')?.value).toBe('native_fork');
  expect(sessionStorage.getItem('vibe.continuation.operation')).toBeNull();
  expect(locked).toHaveBeenLastCalledWith(false);
  expect(rpc.mock.calls.filter(c => c[0] === 'continuation_prepare')).toHaveLength(1);
  await click('打开');
  expect(rpc.mock.calls.filter(c => c[0] === 'continuation_prepare')).toHaveLength(2);
  expect(rpc.mock.calls.filter(c => c[0] === 'continuation_launch')).toHaveLength(2);
});

for (const compact of [false, true]) test(`opened native window releases ${compact ? 'compact' : 'ordinary'} launch lock before session confirmation`, async () => {
  rpc.mockImplementation(async (command, args: any) => {
    if (command === 'continuation_prepare') return nativePlan();
    if (command === 'continuation_discard') return true;
    return { operation_id: args.request.operation_id, state: 'opened', mode: 'native_fork', terminal: { terminal_id: 'new-terminal', host_generation: 'new-generation' }, session_confirmation: { state: 'pending' } };
  });
  if (compact) await renderCompact(); else await render();
  await choose('native_fork');
  if (!compact) await act(async () => container.querySelector<HTMLInputElement>('input[type="checkbox"]')!.click());
  await click(compact ? '打开' : '携带上下文新开窗口');
  expect(sessionStorage.getItem('vibe.continuation.operation')).toBeNull();
  expect(locked).toHaveBeenLastCalledWith(false); expect(opened).toHaveBeenCalledOnce();
  if (!compact) expect(container.textContent).toContain('新会话尚未确认');
  expect(opened.mock.lastCall?.[0].session_confirmation.state).toBe('pending');
  await act(async () => root.render(<div />));
  await renderCompact();
  expect(container.querySelector('select')?.disabled).toBe(false);
  expect(container.textContent).not.toContain('查询启动结果');
});

test('compact ignores old shared operations without querying, overwriting or clearing them', async () => {
  const id = crypto.randomUUID(); sessionStorage.setItem('vibe.continuation.operation', id);
  await renderCompact();
  expect(rpc).not.toHaveBeenCalled(); expect(container.querySelector('select')?.disabled).toBe(false);
  await choose('text_handoff'); await click('复制并打开');
  expect(sessionStorage.getItem('vibe.continuation.operation')).toBe(id);
  expect(rpc.mock.calls.some(c => c[0] === 'continuation_operation')).toBe(false);
  expect(opened).toHaveBeenCalledOnce();
});

for (const state of ['pending', 'outcome_unknown', 'not_found', 'lost-response', 'wrong-id']) test(`compact ${state} prompts list inspection and only creates again on an explicit click`, async () => {
  let launches = 0;
  rpc.mockImplementation(async (command, args: any) => {
    if (command === 'continuation_prepare') return { ...nativePlan(), plan_id: crypto.randomUUID() };
    if (command === 'continuation_discard') return true;
    if (command === 'continuation_launch') {
      launches++;
      if (launches === 1 && state === 'lost-response') throw new Error('lost');
      return { operation_id: state === 'wrong-id' && launches === 1 ? crypto.randomUUID() : args.request.operation_id, state: launches === 1 && state !== 'wrong-id' ? state : 'opened', mode: 'native_fork', session_confirmation: { state: 'pending' } };
    }
    throw new Error(`unexpected ${command}`);
  });
  await renderCompact(); await choose('native_fork'); await click('打开');
  expect(container.textContent).toContain('请先检查终端列表');
  expect(container.textContent).not.toContain('查询启动结果');
  expect(container.textContent).not.toContain('改用文字交接');
  expect(container.querySelector('select')?.disabled).toBe(false); expect(locked).toHaveBeenLastCalledWith(false);
  expect(sessionStorage.getItem('vibe.continuation.operation')).toBeNull();
  expect(launches).toBe(1); expect(opened).not.toHaveBeenCalled();
  await click('打开');
  const calls = rpc.mock.calls.filter(c => c[0] === 'continuation_launch').map(c => (c[1] as any).request);
  expect(calls).toHaveLength(2); expect(calls[0].operation_id).not.toBe(calls[1].operation_id); expect(calls[0].plan_id).not.toBe(calls[1].plan_id);
  expect(rpc.mock.calls.filter(c => c[0] === 'continuation_prepare')).toHaveLength(2);
  expect(rpc.mock.calls.some(c => c[0] === 'continuation_operation')).toBe(false); expect(opened).toHaveBeenCalledOnce();
});

test('compact unconfirmed text preserves the copied preview and requires review of the new plan before another copy', async () => {
  let launches = 0;
  rpc.mockImplementation(async (command, args: any) => {
    if (command === 'continuation_prepare') return { ...structuredClone(plan), plan_id: crypto.randomUUID() };
    if (command === 'continuation_discard') return true;
    if (command === 'continuation_launch') return { operation_id: args.request.operation_id, state: ++launches === 1 ? 'outcome_unknown' : 'opened', mode: 'text_handoff', session_confirmation: { state: 'unavailable' } };
    throw new Error(`unexpected ${command}`);
  });
  await renderCompact(); await choose('text_handoff'); await click('复制并打开');
  expect(container.querySelector('textarea')?.value).toBe(plan.preview.text);
  expect(copy).toHaveBeenCalledOnce(); expect(container.textContent).toContain('请先检查终端列表');
  await click('打开'); expect(copy).toHaveBeenCalledOnce(); expect(launches).toBe(1);
  await click('复制并打开'); expect(copy).toHaveBeenCalledTimes(2); expect(launches).toBe(2);
});

test('the parent blank-launch flight disables compact context and actions', async () => {
  await act(async () => root.render(<ContinuationPanel compact disabled request={request} onBlank={vi.fn()} onOpened={opened} onLock={locked} />));
  expect(container.querySelector('select')?.disabled).toBe(true);
  const button = [...container.querySelectorAll('button')].find(b => b.textContent === '打开')!;
  expect(button.disabled).toBe(true); await act(async () => button.click()); expect(rpc).not.toHaveBeenCalled();
});

for (const leave of ['unmount', 'source change']) test(`compact late launch after ${leave} cannot reopen or overwrite a new explicit operation`, async () => {
  let resolve!: (value: any) => void; let firstId = ''; let launches = 0;
  rpc.mockImplementation(async (command, args: any) => {
    if (command === 'continuation_prepare') return { ...nativePlan(), plan_id: crypto.randomUUID() };
    if (command === 'continuation_discard') return true;
    if (command === 'continuation_launch') {
      if (++launches === 1) { firstId = args.request.operation_id; return new Promise(yes => { resolve = yes; }); }
      return { operation_id: args.request.operation_id, state: 'opened', mode: 'native_fork', session_confirmation: { state: 'pending' } };
    }
    throw new Error(`unexpected ${command}`);
  });
  await renderCompact(); await choose('native_fork'); await click('打开');
  if (leave === 'unmount') await act(async () => root.render(<div />));
  await renderCompact({ ...request, source: { ...request.source, session_id: 'new-source' } });
  expect(container.querySelector('select')?.disabled).toBe(false);
  await choose('native_fork'); await click('打开'); expect(opened).toHaveBeenCalledOnce();
  await act(async () => resolve({ operation_id: firstId, state: 'opened', mode: 'native_fork', session_confirmation: { state: 'pending' } }));
  expect(opened).toHaveBeenCalledOnce(); expect(launches).toBe(2);
  expect(sessionStorage.getItem('vibe.continuation.operation')).toBeNull();
  expect(rpc.mock.calls.some(c => c[0] === 'continuation_operation')).toBe(false);
});

for (const leave of ['none', 'unmount', 'source change']) test(`compact native recheck only prepares and discards late results after ${leave}`, async () => {
  await renderCompact(); await choose('native_fork'); await click('打开');
  let resolve!: (value: ContinuationPlan) => void;
  const original = rpc.getMockImplementation()!;
  rpc.mockImplementation(async (command, args) => command === 'continuation_prepare' ? new Promise<ContinuationPlan>(yes => { resolve = yes; }) : original(command, args));
  await act(async () => { const button = [...container.querySelectorAll('button')].find(b => b.textContent === '重新检查')!; button.click(); button.click(); });
  expect(rpc.mock.calls.filter(c => c[0] === 'continuation_prepare')).toHaveLength(2);
  expect(locked).toHaveBeenLastCalledWith(true);
  if (leave === 'unmount') await act(async () => root.render(<div />));
  if (leave === 'source change') await renderCompact({ ...request, source: { ...request.source, session_id: 'replacement' } });
  await act(async () => resolve({ ...nativePlan(), plan_id: 'recheck' }));
  expect(rpc.mock.calls.some(c => c[0] === 'continuation_launch')).toBe(false);
  if (leave === 'none') {
    await click('打开'); expect(opened).toHaveBeenCalledOnce();
  } else {
    expect(rpc.mock.calls.some(c => c[0] === 'continuation_discard' && (c[1] as any).request.plan_id === 'recheck')).toBe(true);
    expect(opened).not.toHaveBeenCalled();
  }
});

for (const reason of ['source_busy', 'source_changed', 'source_unverified', 'config_changed', 'config_unavailable', 'CapacityExceeded', 'outcome_unknown']) test(`compact ${reason} never offers a text fallback`, async () => {
  rpc.mockImplementation(async () => { throw reason; });
  await renderCompact(); await choose('native_fork'); await click('打开');
  expect(container.textContent).not.toContain('改用文字交接');
  expect(container.querySelector('textarea')).toBeNull();
  expect(copy).not.toHaveBeenCalled();
  expect(rpc.mock.calls.some(c => c[0] === 'continuation_launch')).toBe(false);
});

test('a definite native import failure requires a fresh text plan and another click before copying or launching', async () => {
  let prepared = 0;
  rpc.mockImplementation(async (command, args: any) => {
    if (command === 'continuation_prepare') return { ...nativePlan(), plan_id: `plan-${++prepared}` };
    if (command === 'continuation_discard') return true;
    if (command === 'continuation_launch') return { operation_id: args.request.operation_id, mode: args.request.mode, state: args.request.mode === 'native_fork' ? 'failed' : 'opened', error: 'native_import_unavailable', session_confirmation: { state: 'unavailable' } };
    throw new Error(`unexpected ${command}`);
  });
  await renderCompact(); await choose('native_fork'); await click('打开');
  expect(container.textContent).toContain('改用文字交接');
  await click('改用文字交接');
  expect(rpc.mock.calls.filter(c => c[0] === 'continuation_launch')).toHaveLength(1);
  expect(rpc.mock.calls.filter(c => c[0] === 'continuation_prepare')).toHaveLength(2);
  expect(copy).not.toHaveBeenCalled();
  await click('复制并打开');
  const launches = rpc.mock.calls.filter(c => c[0] === 'continuation_launch').map(c => (c[1] as any).request);
  expect(launches[0]).toMatchObject({ plan_id: 'plan-1', mode: 'native_fork' });
  expect(launches[1]).toMatchObject({ plan_id: 'plan-2', mode: 'text_handoff', context_share_confirmed: true });
  expect(launches[1].operation_id).not.toBe(launches[0].operation_id);
  expect(copy).toHaveBeenCalledOnce(); expect(opened).toHaveBeenCalledOnce();
});

for (const leave of ['none', 'source change', 'unmount']) test(`text fallback double click prepares once and ignores late results after ${leave}`, async () => {
  await renderCompact(); await choose('native_fork'); await click('打开');
  const original = rpc.getMockImplementation()!;
  let resolve!: (p: ContinuationPlan) => void;
  rpc.mockImplementation(async (command, args) => command === 'continuation_prepare' ? new Promise<ContinuationPlan>(yes => { resolve = yes; }) : original(command, args));
  await act(async () => { const button = [...container.querySelectorAll('button')].find(b => b.textContent === '改用文字交接')!; button.click(); button.click(); });
  expect(rpc.mock.calls.filter(c => c[0] === 'continuation_prepare')).toHaveLength(2);
  expect(locked).toHaveBeenLastCalledWith(true);
  if (leave === 'source change') await renderCompact({ ...request, source: { ...request.source, session_id: 'replacement' } });
  if (leave === 'unmount') await act(async () => root.render(<div />));
  await act(async () => resolve({ ...plan, plan_id: 'fallback-new' }));
  expect(copy).not.toHaveBeenCalled(); expect(opened).not.toHaveBeenCalled();
  expect(rpc.mock.calls.some(c => c[0] === 'continuation_launch')).toBe(false);
  if (leave === 'none') {
    expect(container.querySelector('textarea')?.value).toBe(plan.preview.text);
    await click('返回上下文选择');
    expect([...container.querySelectorAll('option')].map(o => o.value)).toEqual(['blank', 'native_fork']);
    expect(container.querySelector('textarea')).toBeNull();
  } else {
    expect(rpc.mock.calls.some(c => c[0] === 'continuation_discard' && (c[1] as any).request.plan_id === 'fallback-new')).toBe(true);
    expect(container.querySelector('textarea')).toBeNull();
  }
});

test('a successful native recheck clears the fallback choice', async () => {
  await renderCompact(); await choose('native_fork'); await click('打开');
  expect(container.textContent).toContain('改用文字交接');
  const original = rpc.getMockImplementation()!;
  rpc.mockImplementation(async (command, args) => command === 'continuation_prepare' ? nativePlan() : original(command, args));
  await click('重新检查');
  expect(container.textContent).not.toContain('改用文字交接');
  expect(copy).not.toHaveBeenCalled();
  expect(rpc.mock.calls.some(c => c[0] === 'continuation_launch')).toBe(false);
});
test("carrying Codex or Claude context into pi names the stock pi target (ADR0400)", async () => {
  for (const source of ["codex:home:source", "claude:home:source"]) {
    await render({ ...request, tool: "pi", source: { ...request.source, session_id: source } });
    await act(async () => { const select = container.querySelector("select")!; select.value = "native_fork"; select.dispatchEvent(new Event("change", { bubbles: true })); });
    expect(container.textContent).toContain("进入后使用原版 pi。");
  }
  await render({ ...request, tool: "codex", source: { ...request.source, session_id: "pi:home:source" } });
  await act(async () => { const select = container.querySelector("select")!; select.value = "native_fork"; select.dispatchEvent(new Event("change", { bubbles: true })); });
  expect(container.textContent).toContain("进入后使用原版 Codex。");
  await render({ ...request, tool: "pi", source: { ...request.source, session_id: "pi:home:source" } });
  await act(async () => { const select = container.querySelector("select")!; select.value = "native_fork"; select.dispatchEvent(new Event("change", { bubbles: true })); });
  expect(container.textContent).not.toContain("进入后使用原版");
});

test("carrying agy context into Codex, Claude or pi names the stock target while reverse does not (ADR0413)", async () => {
  for (const [tool, label] of [["claude", "进入后使用原版 Claude Code。"], ["codex", "进入后使用原版 Codex。"], ["pi", "进入后使用原版 pi。"]] as const) {
    await render({ ...request, tool, source: { ...request.source, session_id: "antigravity:home:source" } });
    await act(async () => { const select = container.querySelector("select")!; select.value = "native_fork"; select.dispatchEvent(new Event("change", { bubbles: true })); });
    expect(container.textContent).toContain(label);
  }
  await render({ ...request, tool: "antigravity", source: { ...request.source, session_id: "codex:home:source" } });
  await act(async () => { const select = container.querySelector("select")!; select.value = "native_fork"; select.dispatchEvent(new Event("change", { bubbles: true })); });
  expect(container.textContent).not.toContain("进入后使用原版");
});
