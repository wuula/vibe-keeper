import { RangeSet, StateEffect, StateField, type EditorState, type Extension } from "@codemirror/state";
import { EditorView, GutterMarker, gutter } from "@codemirror/view";
import { translate as t } from "../../i18n";
import type { GitBlame } from "./api";
import "./messages";

/**
 * ADR0453 §5.11: Blame annotations beside line numbers. The first line of each hunk shows the
 * author and date; markers are mapped through edits so they stay with their lines.
 */
export type BlameInfo = { oid: string; author: string; time: number; summary: string; uncommitted: boolean; first: boolean };

class BlameMarker extends GutterMarker {
  // Text inserted at a line's start goes before the marker, so the marker stays with the line.
  override startSide = 1;
  override endSide = 1;
  constructor(readonly info: BlameInfo, readonly onOpen?: (oid: string) => void) { super(); }
  eq(other: GutterMarker) { return other instanceof BlameMarker && other.info === this.info; }
  toDOM() {
    const node = document.createElement("div");
    node.className = `git-blame-mark${this.info.first ? " first" : ""}${this.info.uncommitted ? " uncommitted" : ""}`;
    if (this.info.first) node.textContent = blameLabel(this.info);
    node.title = this.info.uncommitted ? t("尚未提交") : `${this.info.oid.slice(0, 7)} · ${this.info.author}\n${this.info.summary}`;
    return node;
  }
}

export function blameLabel(info: Pick<BlameInfo, "author" | "time" | "uncommitted">) {
  if (info.uncommitted) return t("尚未提交");
  const date = new Date(info.time * 1000).toLocaleDateString(undefined, { year: "numeric", month: "2-digit", day: "2-digit" });
  return `${info.author.slice(0, 16)} · ${date}`;
}

export const setBlame = StateEffect.define<GitBlame | null>();
type Field = { markers: RangeSet<BlameMarker>; open?: (oid: string) => void };

function build(state: EditorState, blame: GitBlame, open?: (oid: string) => void): RangeSet<BlameMarker> {
  const commits = new Map(blame.commits.map(commit => [commit.oid, commit]));
  const ranges = [];
  for (const hunk of blame.hunks) {
    const commit = commits.get(hunk.oid);
    if (!commit) continue;
    for (let offset = 0; offset < hunk.count; offset += 1) {
      const number = hunk.start + offset;
      if (number < 1 || number > state.doc.lines) continue;
      ranges.push(new BlameMarker({ ...commit, first: offset === 0 }, open).range(state.doc.line(number).from));
    }
  }
  return RangeSet.of(ranges, true);
}

export function blameField(open?: (oid: string) => void) {
  return StateField.define<Field>({
    create: () => ({ markers: RangeSet.empty, open }),
    update(value, transaction) {
      let markers = value.markers.map(transaction.changes);
      for (const effect of transaction.effects) if (effect.is(setBlame)) markers = effect.value ? build(transaction.state, effect.value, value.open) : RangeSet.empty;
      return markers === value.markers ? value : { ...value, markers };
    },
  });
}

/** `[line, label]` for the first line of every hunk (tests and accessibility checks). */
export function blameLabels(state: EditorState, field: StateField<Field>): [number, string][] {
  const out: [number, string][] = [];
  const cursor = state.field(field).markers.iter();
  for (; cursor.value; cursor.next()) if (cursor.value.info.first) out.push([state.doc.lineAt(cursor.from).number, blameLabel(cursor.value.info)]);
  return out;
}

export function blameGutter(options: { onOpenCommit?: (oid: string) => void } = {}): Extension {
  const field = blameField(options.onOpenCommit);
  return [
    field,
    gutter({
      class: "git-blame-gutter",
      markers: view => view.state.field(field).markers,
      domEventHandlers: {
        mousedown(view, line) {
          let oid: string | null = null;
          view.state.field(field).markers.between(line.from, line.from, (_from, _to, marker) => { oid = marker.info.uncommitted ? null : marker.info.oid; });
          if (oid && options.onOpenCommit) { options.onOpenCommit(oid); return true; }
          return false;
        },
      },
    }),
    EditorView.theme({
      ".git-blame-gutter": { width: "150px", borderRight: "1px solid var(--border)", marginRight: "4px" },
      ".git-blame-gutter .cm-gutterElement": { padding: "0 6px", cursor: "pointer" },
      ".git-blame-mark": { overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap", color: "var(--text-muted)", fontSize: "11px" },
      ".git-blame-mark.uncommitted": { color: "var(--warning-text)" },
    }),
  ];
}
