// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { remoteRequest, type RemoteSession, type RemoteSessionRead } from "./remote";
import { RemoteSessions } from "./RemoteSessions";

vi.mock("./remote", async (importOriginal) => ({
  ...(await importOriginal<typeof import("./remote")>()),
  remoteRequest: vi.fn(),
  remoteOperationId: vi.fn(() => "op-unstarted-1"),
}));
(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const request = vi.mocked(remoteRequest);
const PLACEHOLDER_ID = "antigravity:012345abcdef:11111111-1111-4111-8111-111111111111";
const REAL_ID = "antigravity:012345abcdef:22222222-2222-4222-8222-222222222222";

function agySession(
  id: string,
  opts: { notStarted?: boolean; send?: boolean; reason?: RemoteSession["actions"]["send_unavailable_reason"]; status?: RemoteSession["status"] } = {},
): RemoteSession {
  return {
    session_id: id,
    tool: "antigravity",
    working_directory: "/projects/capybara",
    preview: "",
    not_started: opts.notStarted ?? true,
    status: opts.status ?? "idle",
    actions: {
      send: opts.send ?? false,
      stop: false,
      fork: false,
      guard: false,
      send_unavailable_reason: opts.reason,
    },
  };
}

function emptyRead(conversation: RemoteSession): RemoteSessionRead {
  return {
    conversation,
    history: { messages: [], diagnostics: [], truncated: false },
    image_send: false,
  };
}

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  localStorage.clear();
  window.matchMedia = vi.fn().mockImplementation((query: string) => ({
    matches: false,
    media: query,
    addEventListener: vi.fn(),
    removeEventListener: vi.fn(),
  }));
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.clearAllMocks();
});

const flush = () => act(async () => { await Promise.resolve(); await Promise.resolve(); });

async function openFirstCard() {
  const openButton = container.querySelector<HTMLButtonElement>(".remote-session-open");
  expect(openButton).toBeTruthy();
  await act(async () => { openButton!.click(); });
  await flush();
}

test("ADR0544 explains workspace_untrusted and hook_not_ready for unstarted built-in agy", async () => {
  const untrusted = agySession(PLACEHOLDER_ID, { send: false, reason: "workspace_untrusted" });
  request.mockImplementation(async (path: string) => {
    if (path === `/v1/sessions/${encodeURIComponent(PLACEHOLDER_ID)}`) return emptyRead(untrusted);
    throw new Error(`unexpected ${path}`);
  });
  await act(async () => {
    root.render(<RemoteSessions sessions={[untrusted]} refresh={vi.fn()} announce={vi.fn()} />);
  });
  expect(container.textContent).toContain("尚未开始对话");
  await openFirstCard();
  const composerForm = container.querySelector<HTMLFormElement>("form.chat-composer")!;
  const textarea = container.querySelector<HTMLTextAreaElement>("textarea")!;
  expect(composerForm.classList.contains("is-disabled")).toBe(true);
  expect(textarea.disabled).toBe(true);
  expect(textarea.placeholder).toBe("目录未信任，暂时无法输入");
  expect(container.textContent).not.toContain("这个目录尚未在电脑上的 agy 中信任");
  const helpButton = container.querySelector<HTMLButtonElement>('button[aria-label="会话说明"]')!;
  await act(async () => { helpButton.click(); });
  expect(document.querySelector('[role="tooltip"]')?.textContent).toContain("这个目录尚未在电脑上的 agy 中信任");
  await act(async () => { helpButton.click(); });

  const starting = agySession(PLACEHOLDER_ID, { send: false, reason: "hook_not_ready" });
  request.mockImplementation(async (path: string) => {
    if (path === `/v1/sessions/${encodeURIComponent(PLACEHOLDER_ID)}`) return emptyRead(starting);
    throw new Error(`unexpected ${path}`);
  });
  await act(async () => {
    root.render(<RemoteSessions sessions={[starting]} refresh={vi.fn()} announce={vi.fn()} />);
  });
  // Re-open to trigger a fresh read on the starting session.
  await act(async () => {
    container.querySelector<HTMLButtonElement>(".remote-chat-back")?.click();
  });
  await openFirstCard();
  expect(container.querySelector<HTMLTextAreaElement>("textarea")?.placeholder).toBe("正在启动，稍候可输入");
  await act(async () => {
    container.querySelector<HTMLButtonElement>('button[aria-label="会话说明"]')!.click();
  });
  expect(document.querySelector('[role="tooltip"]')?.textContent).toContain("电脑内置终端里的 agy 正在启动");
});

test("ADR0544 sending the first message promotes the view to the real agy session ID", async () => {
  const placeholder = agySession(PLACEHOLDER_ID, { send: true });
  const real = agySession(REAL_ID, { notStarted: false, send: true, status: "in_progress" });
  const refresh = vi.fn();
  const announce = vi.fn();

  request.mockImplementation(async (path: string, body?: object) => {
    if (path === `/v1/sessions/${encodeURIComponent(PLACEHOLDER_ID)}` && !body) {
      return emptyRead(placeholder);
    }
    if (path === `/v1/sessions/${encodeURIComponent(PLACEHOLDER_ID)}/messages` && body) {
      return { accepted: true, native_action_id: "agy-0", session_id: REAL_ID };
    }
    if (path === `/v1/sessions/${encodeURIComponent(REAL_ID)}` && !body) {
      return {
        conversation: real,
        history: {
          messages: [{ id: "agy-0", role: "user", text: "你好 agy" }],
          diagnostics: [],
          truncated: false,
        },
        image_send: false,
      } satisfies RemoteSessionRead;
    }
    if (path === `/v1/sessions/${encodeURIComponent(REAL_ID)}/interactions`) {
      return { available: true, requests: [] };
    }
    throw new Error(`unexpected ${path}`);
  });

  await act(async () => {
    root.render(<RemoteSessions sessions={[placeholder]} refresh={refresh} announce={announce} recoveryScope="scope-1" />);
  });
  await openFirstCard();

  const textarea = container.querySelector<HTMLTextAreaElement>("textarea")!;
  expect(textarea.disabled).toBe(false);
  await act(async () => {
    const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!;
    setter.call(textarea, "你好 agy");
    textarea.dispatchEvent(new Event("input", { bubbles: true }));
  });
  await act(async () => {
    container.querySelector<HTMLButtonElement>("button.chat-send")!.click();
  });
  await flush();

  expect(request).toHaveBeenCalledWith(
    `/v1/sessions/${encodeURIComponent(PLACEHOLDER_ID)}/messages`,
    { operation_id: "op-unstarted-1", text: "你好 agy" },
  );
  expect(request).toHaveBeenCalledWith(
    `/v1/sessions/${encodeURIComponent(REAL_ID)}`,
    undefined,
    expect.any(AbortSignal),
  );
  expect(container.textContent).toContain("你好 agy");
  expect(refresh).toHaveBeenCalled();
});

test("ADR0544 querying an unconfirmed first-message receipt also promotes to the real session ID", async () => {
  const placeholder = agySession(PLACEHOLDER_ID, { send: true });
  const real = agySession(REAL_ID, { notStarted: false, send: true, status: "in_progress" });
  const refresh = vi.fn();

  request.mockImplementation(async (path: string, body?: object) => {
    if (path === `/v1/sessions/${encodeURIComponent(PLACEHOLDER_ID)}` && !body) {
      return emptyRead(placeholder);
    }
    if (path === `/v1/sessions/${encodeURIComponent(PLACEHOLDER_ID)}/messages` && body) {
      throw new TypeError("network lost");
    }
    if (path === `/v1/sessions/${encodeURIComponent(PLACEHOLDER_ID)}/operations/op-unstarted-1`) {
      return { operation_id: "op-unstarted-1", state: "succeeded", native_action_id: "agy-0", session_id: REAL_ID };
    }
    if (path === `/v1/sessions/${encodeURIComponent(REAL_ID)}` && !body) {
      return {
        conversation: real,
        history: {
          messages: [{ id: "agy-0", role: "user", text: "断网重查" }],
          diagnostics: [],
          truncated: false,
        },
        image_send: false,
      } satisfies RemoteSessionRead;
    }
    if (path === `/v1/sessions/${encodeURIComponent(REAL_ID)}/interactions`) {
      return { available: true, requests: [] };
    }
    throw new Error(`unexpected ${path}`);
  });

  await act(async () => {
    root.render(<RemoteSessions sessions={[placeholder]} refresh={refresh} announce={vi.fn()} recoveryScope="scope-2" />);
  });
  await openFirstCard();

  const textarea = container.querySelector<HTMLTextAreaElement>("textarea")!;
  await act(async () => {
    const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!;
    setter.call(textarea, "断网重查");
    textarea.dispatchEvent(new Event("input", { bubbles: true }));
  });
  await act(async () => {
    container.querySelector<HTMLButtonElement>("button.chat-send")!.click();
  });
  await flush();

  const queryButton = [...container.querySelectorAll("button")].find(b => b.textContent === "查询发送结果");
  expect(queryButton).toBeTruthy();
  await act(async () => { queryButton!.click(); });
  await flush();

  expect(request).toHaveBeenCalledWith(
    `/v1/sessions/${encodeURIComponent(PLACEHOLDER_ID)}/operations/op-unstarted-1`,
  );
  expect(request).toHaveBeenCalledWith(
    `/v1/sessions/${encodeURIComponent(REAL_ID)}`,
    undefined,
    expect.any(AbortSignal),
  );
  expect(container.textContent).toContain("断网重查");
  expect(refresh).toHaveBeenCalled();
});
