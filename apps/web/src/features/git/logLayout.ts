import { emptyGraph, layoutGraph, type GraphCommit, type GraphRow, type GraphState } from "./logGraph";

/**
 * ADR0453 §5.10: incremental layout in a Web Worker when available, otherwise on the main
 * thread (tests, very old engines). `append` lays out the next page; `reset` starts over.
 */
export function createLogLayout() {
  let worker: Worker | null = null;
  try {
    worker = typeof Worker === "undefined" ? null : new Worker(new URL("./logGraph.worker.ts", import.meta.url), { type: "module" });
  } catch { worker = null; }
  let state: GraphState = emptyGraph();
  let pendingReset = false;
  let sequence = 0;
  const waiting = new Map<number, (rows: GraphRow[]) => void>();
  if (worker) worker.onmessage = (event: MessageEvent<{ id: number; rows: GraphRow[] }>) => {
    waiting.get(event.data.id)?.(event.data.rows);
    waiting.delete(event.data.id);
  };
  return {
    append(commits: GraphCommit[]): Promise<GraphRow[]> {
      if (!worker) {
        if (pendingReset) { state = emptyGraph(); pendingReset = false; }
        const result = layoutGraph(commits, state);
        state = result.state;
        return Promise.resolve(result.rows);
      }
      const id = ++sequence;
      const reset = pendingReset;
      pendingReset = false;
      return new Promise(resolve => {
        waiting.set(id, resolve);
        worker!.postMessage({ id, reset, commits: commits.map(commit => ({ oid: commit.oid, parents: [...commit.parents] })) });
      });
    },
    reset() { pendingReset = true; },
    dispose() { worker?.terminate(); worker = null; waiting.clear(); },
  };
}
export type LogLayout = ReturnType<typeof createLogLayout>;
