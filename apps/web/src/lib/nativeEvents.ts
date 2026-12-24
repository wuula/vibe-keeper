import { listen } from "@tauri-apps/api/event";

/** Handles teardown before asynchronous Tauri registration finishes (including StrictMode). */
export function nativeEvent(name: string, refresh: () => void): () => void {
  let stopped = false;
  let unsubscribe: (() => void) | undefined;
  void listen(name, () => { if (!stopped) refresh(); }).then((stop) => {
    if (stopped) stop(); else unsubscribe = stop;
  }).catch(() => { /* Polling/initial reads still work on older bridges. */ });
  return () => { stopped = true; unsubscribe?.(); };
}
