// M11-T23: defaults for the push form.
import type { GitStatus } from "./api";

/** Remote and remote branch of an upstream such as `origin/feature` (remote names may contain `/`). */
export function splitUpstream(upstream: string, remotes: string[]): { remote: string; branch: string } | null {
  const remote = [...remotes].sort((a, b) => b.length - a.length).find(name => upstream.startsWith(`${name}/`));
  return remote ? { remote, branch: upstream.slice(remote.length + 1) } : null;
}

export type PushPlan = { remote: string; branch: string; remoteBranch: string; setUpstream: boolean };

/** Push the checked-out branch to its upstream, or to a same-named branch of the first remote. */
export function defaultPush(status: GitStatus, remotes: string[]): PushPlan | null {
  if (status.head.kind !== "branch" || !remotes.length) return null;
  const branch = status.head.name;
  const upstream = status.upstream ? splitUpstream(status.upstream.name, remotes) : null;
  if (upstream) return { remote: upstream.remote, branch, remoteBranch: upstream.branch, setUpstream: false };
  return { remote: remotes.includes("origin") ? "origin" : remotes[0], branch, remoteBranch: branch, setUpstream: true };
}

/** The progress line worth showing: Git's latest, without its trailing spaces. */
export const latestProgress = (lines: string[]) => (lines.at(-1) ?? "").trim();

/** Git's standard transfer phases (M11-T35: shown translated with a progress bar). */
export const PROGRESS_PHASES = ["Enumerating objects", "Counting objects", "Compressing objects", "Writing objects", "Receiving objects", "Resolving deltas", "Updating files", "Checking out files"] as const;
export type ProgressPhase = typeof PROGRESS_PHASES[number];

/** Splits a progress line such as `remote: Counting objects:  42% (42/100)` into its known phase
 *  and percentage; anything else (hook or server text) has neither and is shown as is. */
export function parseProgress(line: string): { phase: ProgressPhase | null; percent: number | null } {
  const text = line.replace(/^remote:\s*/, "");
  const phase = PROGRESS_PHASES.find(name => text.startsWith(`${name}:`)) ?? null;
  const match = phase ? /:\s*(\d{1,3})%/.exec(text) : null;
  const percent = match ? Math.min(100, Number(match[1])) : null;
  return { phase, percent };
}
