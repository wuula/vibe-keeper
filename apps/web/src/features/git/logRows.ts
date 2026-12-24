import type { GraphEdge } from "./logGraph";

/** ADR0453 §5.10: geometry and labels for one Log row. */
export const LANE_WIDTH = 12;
export const LOG_ROW_HEIGHT = 24;
export const laneX = (lane: number) => LANE_WIDTH / 2 + lane * LANE_WIDTH + 2;

/** SVG path for one edge inside a row of height `height` (node at the vertical middle). */
export function edgePath(edge: GraphEdge, height = LOG_ROW_HEIGHT): string {
  const middle = height / 2;
  const from = laneX(edge.from), to = laneX(edge.to);
  if (edge.kind === "pass") return `M${from} 0V${height}`;
  if (edge.kind === "in") return from === to ? `M${from} 0V${middle}` : `M${from} 0C${from} ${middle / 2} ${to} ${middle / 2} ${to} ${middle}`;
  return from === to ? `M${from} ${middle}V${height}` : `M${from} ${middle}C${from} ${middle + middle / 2} ${to} ${middle + middle / 2} ${to} ${height}`;
}

export type RefBadge = { label: string; kind: "head" | "branch" | "remote" | "tag" };

/** Turns `git log --decorate` entries into badges; `HEAD -> main` marks the current branch. */
export function refBadges(refs: readonly string[], remotes: readonly string[] = ["origin"]): RefBadge[] {
  return refs.flatMap((ref): RefBadge[] => {
    if (ref.startsWith("HEAD -> ")) return [{ label: ref.slice(8), kind: "head" }];
    if (ref === "HEAD") return [{ label: "HEAD", kind: "head" }];
    if (ref.startsWith("tag: ")) return [{ label: ref.slice(5), kind: "tag" }];
    const slash = ref.indexOf("/");
    if (slash > 0 && (remotes.includes(ref.slice(0, slash)) || ref.endsWith("/HEAD"))) return ref.endsWith("/HEAD") ? [] : [{ label: ref, kind: "remote" }];
    return [{ label: ref, kind: "branch" }];
  });
}
