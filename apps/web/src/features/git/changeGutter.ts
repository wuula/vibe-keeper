import { Chunk } from "@codemirror/merge";
import { EditorState, RangeSet, StateEffect, StateField, Text, type Extension, type TransactionSpec } from "@codemirror/state";
import { EditorView, GutterMarker, gutter, keymap, showTooltip, type KeyBinding, type Tooltip } from "@codemirror/view";
import { translate as t } from "../../i18n";
import { getShortcut, shortcutPlatform, toCodeMirrorKey } from "../shortcuts/shortcuts";
import "./messages";

/**
 * ADR0453 §7: change markers beside line numbers, against the HEAD version of the file. The
 * base is read once per open/refresh; edits update the chunks incrementally. Clicking a marker
 * shows the original lines with "revert this change", which only edits the buffer.
 */
export type ChangeKind = "added" | "modified" | "deleted";
type GutterState = { base: Text | null; chunks: readonly Chunk[]; active: number | null };

const DIFF = { scanLimit: 500 };
export const setChangeBase = StateEffect.define<string | null>();
const showChange = StateEffect.define<number | null>();

export function chunkKind(chunk: Chunk): ChangeKind {
  return chunk.fromA === chunk.toA ? "added" : chunk.fromB === chunk.toB ? "deleted" : "modified";
}

export const changeField = StateField.define<GutterState>({
  create: () => ({ base: null, chunks: [], active: null }),
  update(value, transaction) {
    let next = value;
    let rebuilt = false;
    for (const effect of transaction.effects) {
      if (effect.is(setChangeBase)) {
        const base = effect.value === null ? null : Text.of(effect.value.split(/\r?\n/));
        next = { base, chunks: base ? Chunk.build(base, transaction.state.doc, DIFF) : [], active: null };
        rebuilt = true;
      } else if (effect.is(showChange)) {
        next = { ...next, active: effect.value };
      }
    }
    // A new base is already diffed against the new document; otherwise follow the edit.
    if (transaction.docChanged && next.base && !rebuilt) {
      next = { ...next, chunks: Chunk.updateB(next.chunks, next.base, transaction.state.doc, transaction.changes, DIFF), active: null };
    }
    return next;
  },
});

/** Chunks with their kind and 1-based line span in the buffer (for tests and the popup). */
export function changeSummary(state: EditorState) {
  const { chunks } = state.field(changeField);
  return chunks.map(chunk => ({
    kind: chunkKind(chunk),
    fromLine: state.doc.lineAt(Math.min(chunk.fromB, state.doc.length)).number,
    toLine: state.doc.lineAt(Math.min(Math.max(chunk.fromB, chunk.endB), state.doc.length)).number,
  }));
}

/** ADR0466: index of the change covering the line at `pos` (same line span as `changeSummary`), or -1. */
export function changeIndexAt(state: EditorState, pos: number): number {
  const field = state.field(changeField, false);
  if (!field) return -1;
  const line = state.doc.lineAt(Math.min(pos, state.doc.length)).number;
  return field.chunks.findIndex(chunk => {
    const from = state.doc.lineAt(Math.min(chunk.fromB, state.doc.length)).number;
    const to = state.doc.lineAt(Math.min(Math.max(chunk.fromB, chunk.endB), state.doc.length)).number;
    return line >= from && line <= to;
  });
}

/** Replaces chunk `index` in the buffer with the HEAD lines (undoable like any edit). */
export function revertChangeSpec(state: EditorState, index: number): TransactionSpec | null {
  const { base, chunks } = state.field(changeField);
  const chunk = chunks[index];
  if (!base || !chunk) return null;
  const docLength = state.doc.length;
  let fromB = chunk.fromB, toB = Math.min(chunk.toB, docLength);
  let original = base.sliceString(chunk.fromA, Math.min(chunk.toA, base.length));
  // A chunk at the very end has no trailing line break on one side; keep separators consistent.
  if (chunk.toB > docLength && chunk.toA <= base.length && original.endsWith("\n")) original = original.slice(0, -1);
  if (chunk.toA > base.length && chunk.toB <= docLength && fromB > 0 && toB === docLength) { fromB -= 1; }
  return { changes: { from: fromB, to: toB, insert: original }, effects: showChange.of(null), userEvent: "input.revert" };
}

class ChangeMarker extends GutterMarker {
  constructor(readonly kind: ChangeKind) { super(); }
  eq(other: GutterMarker) { return other instanceof ChangeMarker && other.kind === this.kind; }
  toDOM() {
    const node = document.createElement("div");
    node.className = `git-change-marker git-change-${this.kind}`;
    node.title = this.kind === "added" ? t("新增的行（点击查看）") : this.kind === "deleted" ? t("此处删除了行（点击查看）") : t("修改的行（点击查看）");
    return node;
  }
}
const markers = { added: new ChangeMarker("added"), modified: new ChangeMarker("modified"), deleted: new ChangeMarker("deleted") };

function markerSet(state: EditorState) {
  const { chunks } = state.field(changeField);
  const ranges = [];
  let last = -1;
  for (const chunk of chunks) {
    const kind = chunkKind(chunk);
    const first = state.doc.lineAt(Math.min(chunk.fromB, state.doc.length));
    if (kind === "deleted") {
      if (first.from > last) { ranges.push(markers.deleted.range(first.from)); last = first.from; }
      continue;
    }
    const end = state.doc.lineAt(Math.min(Math.max(chunk.fromB, chunk.endB), state.doc.length)).number;
    for (let number = first.number; number <= end; number += 1) {
      const line = state.doc.line(number);
      if (line.from > last) { ranges.push(markers[kind].range(line.from)); last = line.from; }
    }
  }
  return RangeSet.of(ranges);
}

function chunkAt(state: EditorState, lineFrom: number) {
  const { chunks } = state.field(changeField);
  const line = state.doc.lineAt(lineFrom);
  return chunks.findIndex(chunk => {
    const first = state.doc.lineAt(Math.min(chunk.fromB, state.doc.length)).number;
    const last = chunkKind(chunk) === "deleted" ? first : state.doc.lineAt(Math.min(Math.max(chunk.fromB, chunk.endB), state.doc.length)).number;
    return line.number >= first && line.number <= last;
  });
}

function popup(state: EditorState, onOpenDiff?: () => void): Tooltip | null {
  const { base, chunks, active } = state.field(changeField);
  const chunk = active === null ? undefined : chunks[active];
  if (!base || !chunk || active === null) return null;
  return {
    pos: Math.min(chunk.fromB, state.doc.length),
    above: false,
    create: view => {
      const dom = document.createElement("div");
      dom.className = "git-change-popup";
      dom.setAttribute("role", "dialog");
      dom.setAttribute("aria-label", t("HEAD 中的原内容"));
      const actions = document.createElement("div");
      actions.className = "git-change-actions";
      const button = (label: string, run: () => void) => {
        const node = document.createElement("button");
        node.type = "button"; node.className = "button subtle"; node.textContent = label;
        node.addEventListener("mousedown", event => event.preventDefault());
        node.addEventListener("click", run);
        actions.append(node);
      };
      const editable = view.state.facet(EditorView.editable) && !view.state.readOnly;
      if (editable) button(t("回滚此块"), () => { const spec = revertChangeSpec(view.state, active); if (spec) view.dispatch(spec); view.focus(); });
      if (onOpenDiff) button(t("在改动中查看"), () => { view.dispatch({ effects: showChange.of(null) }); onOpenDiff(); });
      button(t("关闭"), () => { view.dispatch({ effects: showChange.of(null) }); view.focus(); });
      const original = base.sliceString(chunk.fromA, Math.min(chunk.endA, base.length));
      const body = document.createElement("pre");
      body.className = "git-change-original";
      body.textContent = chunk.fromA === chunk.toA ? t("这些行是新增的（HEAD 中没有）。") : original;
      dom.append(actions, body);
      return { dom };
    },
  };
}

/** ADR0459: jumps to the next or previous Git change hunk in a file editor and opens its preview. */
export function stepFileChange(view: EditorView, forward: boolean): boolean {
  const { chunks, active } = view.state.field(changeField);
  if (!chunks.length) return false;
  let next: number;
  if (active !== null && active >= 0 && active < chunks.length) {
    next = (active + (forward ? 1 : -1) + chunks.length) % chunks.length;
  } else {
    const head = view.state.selection.main.head;
    if (forward) {
      const found = chunks.findIndex(chunk => chunk.fromB > head);
      next = found >= 0 ? found : 0;
    } else {
      let found = -1;
      for (let i = chunks.length - 1; i >= 0; i -= 1) if (chunks[i].fromB < head) { found = i; break; }
      next = found >= 0 ? found : chunks.length - 1;
    }
  }
  const pos = Math.min(chunks[next].fromB, view.state.doc.length);
  view.dispatch({
    selection: { anchor: pos },
    effects: [EditorView.scrollIntoView(pos, { y: "center" }), showChange.of(next)],
  });
  return true;
}

export function changeGutterKeymap(): Extension {
  const platform = shortcutPlatform();
  const bindings: KeyBinding[] = [];
  const nextKey = toCodeMirrorKey(getShortcut("diffNextChange", platform));
  const prevKey = toCodeMirrorKey(getShortcut("diffPrevChange", platform));
  if (nextKey) bindings.push({ key: nextKey, preventDefault: true, run: view => stepFileChange(view, true) });
  if (prevKey) bindings.push({ key: prevKey, preventDefault: true, run: view => stepFileChange(view, false) });
  return keymap.of(bindings);
}

export function changeGutter(options: { onOpenDiff?: () => void } = {}): Extension {
  return [
    changeField,
    gutter({
      class: "git-change-gutter",
      markers: view => markerSet(view.state),
      domEventHandlers: {
        mousedown(view, line) {
          const index = chunkAt(view.state, line.from);
          if (index < 0) return false;
          view.dispatch({ effects: showChange.of(view.state.field(changeField).active === index ? null : index) });
          return true;
        },
      },
    }),
    showTooltip.compute([changeField], state => popup(state, options.onOpenDiff)),
    keymap.of([{ key: "Escape", run: view => { if (view.state.field(changeField).active === null) return false; view.dispatch({ effects: showChange.of(null) }); return true; } }]),
    EditorView.theme({
      ".git-change-gutter": { width: "4px", marginRight: "2px" },
      ".git-change-gutter .cm-gutterElement": { padding: "0", cursor: "pointer" },
      ".git-change-marker": { width: "3px", height: "100%" },
      ".git-change-added": { backgroundColor: "var(--accent)" },
      ".git-change-modified": { backgroundColor: "var(--warning-text)" },
      ".git-change-deleted": { height: "0", borderTop: "5px solid transparent", borderBottom: "5px solid transparent", borderLeft: "5px solid var(--danger-text)", marginTop: "-5px" },
      ".git-change-popup": { maxWidth: "min(640px, 80vw)", padding: "6px", fontSize: "12px" },
      ".git-change-actions": { display: "flex", gap: "6px", marginBottom: "6px" },
      ".git-change-original": { margin: "0", maxHeight: "240px", overflow: "auto", padding: "4px 6px", background: "color-mix(in srgb, var(--danger-text) 10%, transparent)", whiteSpace: "pre", fontFamily: "var(--mono, ui-monospace, monospace)" },
    }),
  ];
}
