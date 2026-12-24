// ADR0457 §1: which repositories have a network operation running, so the Git view asks the
// Service for pending Git/ssh questions only while one can exist (no polling otherwise).
import { useSyncExternalStore } from "react";

const running = new Map<string, number>();
const listeners = new Set<() => void>();
const emit = () => { for (const listener of listeners) listener(); };

/** Marks a network operation as running for `repoKey`; call the returned function when it ends. */
export function beginGitNetwork(repoKey: string): () => void {
  running.set(repoKey, (running.get(repoKey) ?? 0) + 1);
  emit();
  let ended = false;
  return () => {
    if (ended) return;
    ended = true;
    const left = (running.get(repoKey) ?? 1) - 1;
    if (left > 0) running.set(repoKey, left); else running.delete(repoKey);
    emit();
  };
}

export const gitNetworkActive = (repoKey: string | null) => repoKey !== null && running.has(repoKey);

function subscribe(listener: () => void) {
  listeners.add(listener);
  return () => { listeners.delete(listener); };
}

export function useGitNetworkActive(repoKey: string | null) {
  return useSyncExternalStore(subscribe, () => gitNetworkActive(repoKey));
}

/** ssh host-key questions are confirmed with yes/no; everything else is typed. */
export const promptKind = (text: string, secret: boolean): "confirm" | "secret" | "text" =>
  /\(yes\/no/i.test(text) ? "confirm" : secret ? "secret" : "text";
