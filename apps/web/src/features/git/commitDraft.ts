/**
 * ADR0453 §7: commit message drafts, kept per repository in this browser's local storage only
 * (never sent to the Service until committed). Bounded and cleared after a commit.
 */
const PREFIX = "vibe.git.commitDraft.v1:";
const MAX_CHARS = 64 * 1024;
type Store = Pick<Storage, "getItem" | "setItem" | "removeItem">;

const storage = (): Store | null => { try { return window.localStorage; } catch { return null; } };

export function loadDraft(repoKey: string, store: Store | null = storage()): string {
  try { return store?.getItem(PREFIX + repoKey)?.slice(0, MAX_CHARS) ?? ""; } catch { return ""; }
}

export function saveDraft(repoKey: string, text: string, store: Store | null = storage()) {
  try {
    if (text.trim()) store?.setItem(PREFIX + repoKey, text.slice(0, MAX_CHARS));
    else store?.removeItem(PREFIX + repoKey);
  } catch { /* drafts are best effort */ }
}

export const clearDraft = (repoKey: string, store: Store | null = storage()) => saveDraft(repoKey, "", store);
