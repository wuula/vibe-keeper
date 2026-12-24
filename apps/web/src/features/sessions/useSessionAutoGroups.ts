import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { gitToplevels } from "../git/api";
import { listWorkspaceRoots, type WorkspaceRoot } from "../workspace/api";
import { autoGroupPath, pathsNeedingToplevel, saveAutoGroups, type AutoGroups } from "./sessionAutoGroups";

/** ADR0513: repository lookups stay valid this long; "refresh list" clears them sooner. */
const TOPLEVEL_TTL_MS = 5 * 60 * 1000;
const BATCH = 256;
type Cached = { value: string | null; at: number };

const rootPaths = (roots: readonly WorkspaceRoot[]) => roots.filter(root => !root.scratch).map(root => root.path);

/**
 * ADR0513: automatic session groups for the main window. Reads the workspace roots and asks the
 * Service for repository top levels of the other directories; a failed lookup leaves the
 * directory as its own group. The result is shared with the mini window through local storage.
 */
export function useSessionAutoGroups(paths: readonly string[], enabled: boolean) {
  const [roots, setRootPaths] = useState<string[]>([]);
  // Workspace directories need no Git lookup, so lookups wait for the first roots read to settle.
  const [rootsRead, setRootsRead] = useState(false);
  const [version, setVersion] = useState(0);
  const [tick, setTick] = useState(0);
  const cache = useRef(new Map<string, Cached>());
  const mounted = useRef(true);
  useEffect(() => { mounted.current = true; return () => { mounted.current = false; }; }, []);
  const pathsKey = [...new Set(paths)].sort().join("\n");

  useEffect(() => {
    if (!enabled) return;
    let alive = true;
    listWorkspaceRoots().then(value => { if (alive) setRootPaths(rootPaths(value.roots)); }, () => undefined)
      .finally(() => { if (alive) setRootsRead(true); });
    const timer = window.setInterval(() => setTick(value => value + 1), TOPLEVEL_TTL_MS);
    return () => { alive = false; window.clearInterval(timer); };
  }, [enabled]);

  useEffect(() => {
    if (!enabled || !rootsRead) return;
    const now = Date.now();
    const missing = pathsNeedingToplevel(pathsKey ? pathsKey.split("\n") : [], roots)
      .filter(path => { const hit = cache.current.get(path); return !hit || now - hit.at >= TOPLEVEL_TTL_MS; });
    for (let start = 0; start < missing.length; start += BATCH) {
      const batch = missing.slice(start, start + BATCH);
      // Mark the batch first so overlapping renders do not ask again while it is in flight.
      for (const path of batch) cache.current.set(path, { value: cache.current.get(path)?.value ?? null, at: now });
      gitToplevels(batch).then(result => {
        const values = Array.isArray(result?.toplevels) && result.toplevels.length === batch.length ? result.toplevels : null;
        if (!values) return;
        let changed = false;
        batch.forEach((path, index) => {
          const value = typeof values[index] === "string" ? values[index] : null;
          if (cache.current.get(path)?.value !== value) changed = true;
          cache.current.set(path, { value, at: Date.now() });
        });
        // Results that land after the paths changed still count: those paths are not asked again.
        if (mounted.current && changed) setVersion(value => value + 1);
      }, () => undefined);
    }
  }, [enabled, rootsRead, pathsKey, roots, tick]);

  const toplevels = useMemo(() => new Map([...cache.current].map(([path, hit]) => [path, hit.value])), [version, pathsKey]);
  const groupOf = useCallback((path: string) => autoGroupPath(path, roots, toplevels), [roots, toplevels]);

  useEffect(() => {
    if (!enabled) return;
    const groups: AutoGroups = {};
    for (const path of pathsKey ? pathsKey.split("\n") : []) {
      const group = groupOf(path);
      if (group !== path) groups[path] = group;
    }
    try { saveAutoGroups(window.localStorage, groups); } catch { /* storage unavailable */ }
  }, [enabled, pathsKey, groupOf]);

  const setRoots = useCallback((next: readonly WorkspaceRoot[]) => {
    setRootsRead(true);
    setRootPaths(current => {
      const paths = rootPaths(next);
      return paths.join("\n") === current.join("\n") ? current : paths;
    });
  }, []);
  // Keep the known values (no regrouping flash); only make every entry due for a new lookup.
  const refresh = useCallback(() => { for (const hit of cache.current.values()) hit.at = 0; setTick(value => value + 1); }, []);
  return { groupOf, setRoots, refresh };
}
