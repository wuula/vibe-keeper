/**
 * ADR0433: VS Code-like editor groups for the workbench top area. Each tab key lives in exactly one
 * group; groups sit side by side, an emptied group disappears and at least one group always exists.
 */
export type EditorGroup = { id: string; keys: string[]; active: string | null };
export type EditorGroups = { groups: EditorGroup[]; focused: string; ratios: number[] };

export const EDITOR_GROUPS_MAX = 3;
/** Each group keeps at least this share of the top area's width. */
export const EDITOR_GROUP_MIN_RATIO = 0.15;

let nextId = 1;
export const newGroupId = () => `group-${nextId++}`;
const even = (count: number) => Array.from({ length: count }, () => 1 / count);

export function emptyEditorGroups(): EditorGroups {
  const id = newGroupId();
  return { groups: [{ id, keys: [], active: null }], focused: id, ratios: [1] };
}

export const groupOf = (state: EditorGroups, key: string) => state.groups.find(group => group.keys.includes(key));
export const focusedGroup = (state: EditorGroups) => state.groups.find(group => group.id === state.focused) ?? state.groups[0];
/** The tab shown in the focused group, used for "reveal current file". */
export const focusedTab = (state: EditorGroups) => focusedGroup(state).active;
export const allKeys = (state: EditorGroups) => state.groups.flatMap(group => group.keys);

/** Drops empty groups (keeping one), keeps ratios aligned and the focus on an existing group. */
function normalize(state: EditorGroups): EditorGroups {
  const kept = state.groups.map((group, index) => ({ group, ratio: state.ratios[index] ?? 0 })).filter(row => row.group.keys.length);
  if (!kept.length) {
    const first = state.groups.find(group => group.id === state.focused) ?? state.groups[0];
    return { groups: [{ ...first, keys: [], active: null }], focused: first.id, ratios: [1] };
  }
  const total = kept.reduce((sum, row) => sum + row.ratio, 0);
  const ratios = total > 0 ? kept.map(row => row.ratio / total) : even(kept.length);
  const groups = kept.map(row => row.group);
  const focused = groups.some(group => group.id === state.focused) ? state.focused : groups[Math.min(state.groups.findIndex(group => group.id === state.focused), groups.length - 1)]?.id ?? groups[0].id;
  return { groups, focused, ratios };
}

/** Opens a tab in the focused group after its active tab, or focuses it where it already is. */
export function openTab(state: EditorGroups, key: string, groupId = state.focused): EditorGroups {
  const existing = groupOf(state, key);
  if (existing) return { ...state, focused: existing.id, groups: state.groups.map(group => group.id === existing.id ? { ...group, active: key } : group) };
  const target = state.groups.find(group => group.id === groupId) ?? focusedGroup(state);
  return { ...state, focused: target.id, groups: state.groups.map(group => {
    if (group.id !== target.id) return group;
    const at = group.active ? group.keys.indexOf(group.active) + 1 : group.keys.length;
    return { ...group, keys: [...group.keys.slice(0, at), key, ...group.keys.slice(at)], active: key };
  }) };
}

export function selectTab(state: EditorGroups, key: string): EditorGroups {
  const group = groupOf(state, key);
  if (!group) return state;
  return { ...state, focused: group.id, groups: state.groups.map(row => row.id === group.id ? { ...row, active: key } : row) };
}

export const focusGroup = (state: EditorGroups, id: string): EditorGroups => state.groups.some(group => group.id === id) && state.focused !== id ? { ...state, focused: id } : state;

/** Removes tabs; a group whose active tab closed activates its neighbour, and empty groups close. */
export function closeTabs(state: EditorGroups, keys: ReadonlySet<string>): EditorGroups {
  if (!allKeys(state).some(key => keys.has(key))) return state;
  return normalize({ ...state, groups: state.groups.map(group => {
    const remaining = group.keys.filter(key => !keys.has(key));
    if (remaining.length === group.keys.length) return group;
    let active = group.active;
    if (!active || keys.has(active)) {
      const index = active ? group.keys.indexOf(active) : 0;
      active = remaining[Math.min(index, remaining.length - 1)] ?? null;
    }
    return { ...group, keys: remaining, active };
  }) });
}

/** Moves a tab into another group at `index` (end by default) and focuses it there. */
export function moveTab(state: EditorGroups, key: string, toGroupId: string, index?: number): EditorGroups {
  const from = groupOf(state, key);
  const to = state.groups.find(group => group.id === toGroupId);
  if (!from || !to) return state;
  const groups = state.groups.map(group => {
    let keys = group.keys.filter(row => row !== key);
    let active = group.active;
    if (group.id === to.id) {
      const at = Math.max(0, Math.min(index ?? keys.length, keys.length));
      keys = [...keys.slice(0, at), key, ...keys.slice(at)];
      active = key;
    } else if (group.id === from.id && active === key) {
      const old = group.keys.indexOf(key);
      active = keys[Math.min(old, keys.length - 1)] ?? null;
    }
    return { ...group, keys, active };
  });
  return normalize({ ...state, groups, focused: to.id });
}

export const canSplit = (state: EditorGroups, key: string) => {
  const group = groupOf(state, key);
  return !!group && group.keys.length > 1 && state.groups.length < EDITOR_GROUPS_MAX;
};

/** "Split right": moves the tab into a new group right of its own; the new group takes half its width. */
export function splitRight(state: EditorGroups, key: string): EditorGroups {
  if (!canSplit(state, key)) return state;
  const from = groupOf(state, key)!;
  const index = state.groups.indexOf(from);
  const id = newGroupId();
  const groups = [...state.groups.slice(0, index + 1), { id, keys: [], active: null }, ...state.groups.slice(index + 1)];
  const half = state.ratios[index] / 2;
  const ratios = [...state.ratios.slice(0, index), half, half, ...state.ratios.slice(index + 1)];
  return moveTab({ ...state, groups, ratios }, key, id);
}

/** Moves the boundary after group `index` by `delta` (a share of the width), keeping both sides above the minimum. */
export function resizeGroups(ratios: number[], index: number, delta: number): number[] {
  if (index < 0 || index >= ratios.length - 1) return ratios;
  const pair = ratios[index] + ratios[index + 1];
  const left = Math.max(EDITOR_GROUP_MIN_RATIO, Math.min(pair - EDITOR_GROUP_MIN_RATIO, ratios[index] + delta));
  return ratios.map((ratio, at) => at === index ? left : at === index + 1 ? pair - left : ratio);
}

/** Reorders a tab inside its group (drag within the strip). */
export function reorderTab(state: EditorGroups, key: string, index: number): EditorGroups {
  const group = groupOf(state, key);
  return group ? moveTab(state, key, group.id, index) : state;
}

/** ADR0461 (M12-T11): opens a sibling view key of the same file in the right/new editor group. */
export function openSplitCopy(state: EditorGroups, sourceKey: string, copyKey: string): EditorGroups {
  const from = groupOf(state, sourceKey);
  if (!from) return openTab(state, copyKey);
  const index = state.groups.indexOf(from);
  const right = state.groups[index + 1];
  if (right) return openTab(state, copyKey, right.id);
  if (state.groups.length >= EDITOR_GROUPS_MAX) {
    const other = state.groups.find(group => group.id !== from.id);
    return other ? openTab(state, copyKey, other.id) : openTab(state, copyKey, from.id);
  }
  const id = newGroupId();
  const groups = [...state.groups.slice(0, index + 1), { id, keys: [copyKey], active: copyKey }, ...state.groups.slice(index + 1)];
  const half = state.ratios[index] / 2;
  const ratios = [...state.ratios.slice(0, index), half, half, ...state.ratios.slice(index + 1)];
  return { groups, focused: id, ratios };
}

/** ADR0461 (M12-T11): keeps pinned tabs grouped at the start of their editor group. */
export function sortPinnedInGroup(state: EditorGroups, key: string, pinned: ReadonlySet<string>): EditorGroups {
  const group = groupOf(state, key);
  if (!group) return state;
  const pinnedKeys = group.keys.filter(k => pinned.has(k));
  const rest = group.keys.filter(k => !pinned.has(k));
  const nextKeys = [...pinnedKeys, ...rest];
  return { ...state, groups: state.groups.map(row => row.id === group.id ? { ...row, keys: nextKeys } : row) };
}
