import type { GitStatusEntry } from "./api";

/** ADR0453 §4: which two layers a diff compares; the right side of `*_worktree` is editable. */
export type DiffMode = "head_worktree" | "index_worktree" | "head_index";
export type DiffLayer = "head" | "index" | "worktree";
export const DIFF_MODES: DiffMode[] = ["head_worktree", "index_worktree", "head_index"];
export const MODE_LAYERS: Record<DiffMode, [DiffLayer, DiffLayer]> = {
  head_worktree: ["head", "worktree"],
  index_worktree: ["index", "worktree"],
  head_index: ["head", "index"],
};

/** IDEA-like default: HEAD against the working tree, or HEAD against the index when only staged. */
export function defaultDiffMode(entry: Pick<GitStatusEntry, "index" | "worktree">): DiffMode {
  return entry.worktree === "unmodified" && entry.index !== "unmodified" ? "head_index" : "head_worktree";
}
