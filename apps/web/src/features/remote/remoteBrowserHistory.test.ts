import { describe, expect, test, vi } from "vitest";
import {
  pushRemoteHistory,
  readRemoteHistoryState,
  replaceRemoteHistory,
  syncInitialRemoteHistory,
  withRemoteHistoryState,
  type RemoteHistoryLike,
} from "./remoteBrowserHistory";

function fakeHistory(initialState: unknown = null) {
  const entries: { state: unknown; url: string }[] = [{ state: initialState, url: "/remote#vk1.testkey" }];
  let index = 0;
  const api: RemoteHistoryLike = {
    get state() { return entries[index]?.state ?? null; },
    replaceState(state: unknown, _unused: string, url?: string | URL | null) {
      entries[index] = { state, url: String(url ?? entries[index]?.url ?? "") };
    },
    pushState(state: unknown, _unused: string, url?: string | URL | null) {
      entries.splice(index + 1);
      entries.push({ state, url: String(url ?? entries[index]?.url ?? "") });
      index = entries.length - 1;
    },
    back() {
      if (index > 0) index -= 1;
    },
  };
  return { api, entries, index: () => index };
}

describe("ADR0548 remoteBrowserHistory", () => {
  test("reads only valid home/session/file states and rejects malformed inputs", () => {
    expect(readRemoteHistoryState(null)).toBeNull();
    expect(readRemoteHistoryState("home")).toBeNull();
    expect(readRemoteHistoryState({ vibeRemote: "home" })).toEqual({ vibeRemote: "home" });
    expect(readRemoteHistoryState({ vibeRemote: "session", sessionId: "s1" })).toEqual({ vibeRemote: "session", sessionId: "s1" });
    expect(readRemoteHistoryState({ vibeRemote: "file", sessionId: "s1" })).toEqual({ vibeRemote: "file", sessionId: "s1" });
    expect(readRemoteHistoryState({ vibeRemote: "session", sessionId: "" })).toBeNull();
    expect(readRemoteHistoryState({ vibeRemote: "unknown" })).toBeNull();
  });

  test("preserves unrelated history keys and drops sessionId when returning home", () => {
    expect(withRemoteHistoryState({ custom: 1, sessionId: "s1", vibeRemote: "session" }, { vibeRemote: "home" }))
      .toEqual({ custom: 1, vibeRemote: "home" });
    expect(withRemoteHistoryState({ custom: 1 }, { vibeRemote: "session", sessionId: "s2" }))
      .toEqual({ custom: 1, vibeRemote: "session", sessionId: "s2" });
  });

  test("preserves the exact relay URL fragment on push and replace", () => {
    const relayUrl = "https://relay.example/remote#vk1." + "a".repeat(87);
    const { api, entries } = fakeHistory();
    replaceRemoteHistory(api, { vibeRemote: "home" }, relayUrl);
    pushRemoteHistory(api, { vibeRemote: "session", sessionId: "s1" }, relayUrl);
    expect(entries.map(entry => entry.url)).toEqual([relayUrl, relayUrl]);
    expect(readRemoteHistoryState(api.state)).toEqual({ vibeRemote: "session", sessionId: "s1" });
  });

  test("syncInitialRemoteHistory handles home, reloaded session, fresh recovered tab, and stale file reload", () => {
    const url = "https://example.test/remote#vk1.keep";

    // Home mount stamps home in place without pushing.
    const home = fakeHistory(null);
    syncInitialRemoteHistory(home.api, null, url);
    expect(home.entries).toHaveLength(1);
    expect(readRemoteHistoryState(home.api.state)).toEqual({ vibeRemote: "home" });

    // Fresh tab restoring a saved session establishes [home, session] so Back reaches home.
    const freshTab = fakeHistory(null);
    syncInitialRemoteHistory(freshTab.api, "s1", url);
    expect(freshTab.entries).toHaveLength(2);
    expect(readRemoteHistoryState(freshTab.entries[0].state)).toEqual({ vibeRemote: "home" });
    expect(readRemoteHistoryState(freshTab.api.state)).toEqual({ vibeRemote: "session", sessionId: "s1" });

    // Reloaded session keeps the existing entry instead of duplicating it.
    const reloaded = fakeHistory({ vibeRemote: "home" });
    pushRemoteHistory(reloaded.api, { vibeRemote: "session", sessionId: "s1" }, url);
    syncInitialRemoteHistory(reloaded.api, "s1", url);
    expect(reloaded.entries).toHaveLength(2);
    expect(reloaded.index()).toBe(1);

    // Reloaded while in an unpersisted file viewer unwinds back to the session entry.
    const fromFile = fakeHistory({ vibeRemote: "home" });
    pushRemoteHistory(fromFile.api, { vibeRemote: "session", sessionId: "s1" }, url);
    pushRemoteHistory(fromFile.api, { vibeRemote: "file", sessionId: "s1" }, url);
    const backSpy = vi.spyOn(fromFile.api, "back");
    syncInitialRemoteHistory(fromFile.api, "s1", url);
    expect(backSpy).toHaveBeenCalledTimes(1);
    expect(readRemoteHistoryState(fromFile.api.state)).toEqual({ vibeRemote: "session", sessionId: "s1" });
  });
});
