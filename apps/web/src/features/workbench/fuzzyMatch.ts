/**
 * ADR0449: VS Code-like fuzzy matching for quick open. Every query character must appear in order
 * (case-insensitive; spaces are ignored). Matches in the file name, at word starts and in runs
 * score higher, as do shorter paths.
 */
export type FuzzyMatch = { score: number; positions: number[] };

const boundary = (path: string, index: number) => index === 0 || "/\\-_. ".includes(path[index - 1]) || (/[a-z]/.test(path[index - 1]) && /[A-Z]/.test(path[index]));

/** Greedy match of `query` in `text` from `start`; positions are indexes into `text`. */
function matchFrom(query: string, text: string, lower: string, start: number): number[] | null {
  const positions: number[] = [];
  let at = start;
  for (const character of query) {
    // Prefer a word start ahead over the first plain occurrence.
    let found = -1;
    for (let index = lower.indexOf(character, at); index !== -1; index = lower.indexOf(character, index + 1)) {
      if (found === -1) found = index;
      if (boundary(text, index)) { found = index; break; }
      if (positions.length && index === positions[positions.length - 1] + 1) { found = index; break; }
    }
    if (found === -1) return null;
    positions.push(found);
    at = found + 1;
  }
  return positions;
}

function scoreOf(text: string, positions: number[], nameStart: number): number {
  let score = 0;
  positions.forEach((position, index) => {
    score += 1;
    if (position >= nameStart) score += 2;
    if (boundary(text, position)) score += 3;
    if (index && position === positions[index - 1] + 1) score += 4;
  });
  if (positions.length && positions[0] === nameStart) score += 4;
  return score * 100 - text.length;
}

export function fuzzyMatch(rawQuery: string, path: string): FuzzyMatch | null {
  const query = rawQuery.replace(/\s+/g, "").toLowerCase();
  if (!query) return { score: 0, positions: [] };
  const lower = path.toLowerCase();
  const nameStart = Math.max(path.lastIndexOf("/"), path.lastIndexOf("\\")) + 1;
  // Try matching inside the file name first, then across the whole path.
  const candidates = [matchFrom(query, path, lower, nameStart), matchFrom(query, path, lower, 0)].filter((value): value is number[] => value !== null);
  if (!candidates.length) return null;
  let best: FuzzyMatch | null = null;
  for (const positions of candidates) {
    const score = scoreOf(path, positions, nameStart);
    if (!best || score > best.score) best = { score, positions };
  }
  return best;
}

/** Best `limit` matches, highest score first; ties keep the input order. */
export function rankFuzzy<T>(query: string, items: readonly T[], pathOf: (item: T) => string, limit: number): { item: T; match: FuzzyMatch }[] {
  const ranked: { item: T; match: FuzzyMatch; order: number }[] = [];
  items.forEach((item, order) => { const match = fuzzyMatch(query, pathOf(item)); if (match) ranked.push({ item, match, order }); });
  ranked.sort((a, b) => b.match.score - a.match.score || a.order - b.order);
  return ranked.slice(0, limit).map(({ item, match }) => ({ item, match }));
}
