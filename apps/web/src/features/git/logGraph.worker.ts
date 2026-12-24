/// <reference lib="webworker" />
import { emptyGraph, layoutGraph, type GraphCommit, type GraphState } from "./logGraph";

/** ADR0453 §5.10: keeps one layout's lane state off the main thread. */
let state: GraphState = emptyGraph();
self.onmessage = (event: MessageEvent<{ id: number; reset?: boolean; commits: GraphCommit[] }>) => {
  if (event.data.reset) state = emptyGraph();
  const result = layoutGraph(event.data.commits, state);
  state = result.state;
  (self as unknown as Worker).postMessage({ id: event.data.id, rows: result.rows });
};
