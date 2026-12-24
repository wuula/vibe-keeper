/**
 * ADR0453 §5.10: commit graph lanes, computed incrementally page by page. Each row records the
 * node's lane and the line segments drawn in that row: `pass` continues a lane straight down,
 * `in` joins a lane into the node from above, `out` leaves the node towards a parent's lane.
 */
export type GraphCommit = { oid: string; parents: readonly string[] };
export type GraphEdge = { kind: "pass" | "in" | "out"; from: number; to: number; color: number };
export type GraphRow = { lane: number; color: number; edges: GraphEdge[]; width: number };
export type GraphState = { lanes: (string | null)[]; colors: number[]; nextColor: number };

export const PALETTE_SIZE = 8;
export const emptyGraph = (): GraphState => ({ lanes: [], colors: [], nextColor: 0 });

function freeSlot(lanes: (string | null)[]) {
  const index = lanes.indexOf(null);
  return index < 0 ? lanes.length : index;
}

export function layoutGraph(commits: readonly GraphCommit[], previous: GraphState = emptyGraph()): { rows: GraphRow[]; state: GraphState } {
  const lanes = [...previous.lanes];
  const colors = [...previous.colors];
  let nextColor = previous.nextColor;
  const color = () => { const value = nextColor % PALETTE_SIZE; nextColor += 1; return value; };
  const rows: GraphRow[] = [];
  for (const commit of commits) {
    const edges: GraphEdge[] = [];
    let lane = lanes.indexOf(commit.oid);
    const expected = lane >= 0;
    if (!expected) { lane = freeSlot(lanes); colors[lane] = color(); }
    const nodeColor = colors[lane];
    const topWidth = lanes.length;
    for (let index = 0; index < lanes.length; index += 1) {
      const oid = lanes[index];
      if (oid === null) continue;
      if (index === lane) edges.push({ kind: "in", from: index, to: lane, color: colors[index] });
      else if (oid === commit.oid) { edges.push({ kind: "in", from: index, to: lane, color: colors[index] }); lanes[index] = null; }
      else edges.push({ kind: "pass", from: index, to: index, color: colors[index] });
    }
    const [first, ...others] = commit.parents;
    lanes[lane] = first ?? null;
    if (first !== undefined) edges.push({ kind: "out", from: lane, to: lane, color: nodeColor });
    for (const parent of others) {
      let target = lanes.indexOf(parent);
      if (target < 0) { target = freeSlot(lanes); lanes[target] = parent; colors[target] = color(); }
      edges.push({ kind: "out", from: lane, to: target, color: colors[target] });
    }
    while (lanes.length && lanes[lanes.length - 1] === null) { lanes.pop(); colors.pop(); }
    rows.push({ lane, color: nodeColor, edges, width: Math.max(topWidth, lanes.length, lane + 1) });
  }
  return { rows, state: { lanes, colors, nextColor } };
}
