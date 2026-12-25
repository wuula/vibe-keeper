import { useEffect, useMemo, useRef, useState } from "react";
import { translate as t } from "../../i18n";
import { readWorkspaceFile, rootTarget, utf8Base64, workspaceErrorCode, writeFile, type WorkspaceRoot } from "../workspace/api";
import { notifyWorkspaceChanged } from "../workspace/changeEvents";
import { gitIntegrate, gitMergeFile, type GitRepoTarget, type GitRepository } from "./api";
import { decodeBase64Text } from "./blobText";
import { rootRelative } from "./changeList";
import { autoResolve, choose, conflictsOf, joinResult, parseMerged, type MergeChoice, type MergeSegment } from "./mergeModel";
import { gitWriteError } from "./writeErrors";
import { FontSizeControl, fontSizeKeyDown } from "../workbench/FontSizeControl";
import { ToolbarIcon, ToolbarMenu, ToolbarMenuItem } from "../workbench/ToolbarMenu";
import "./git.css";
import "./messages";

/** ADR0454: a three-way merge tab for one conflicted file. */
export type MergeTabModel = { key: string; root: WorkspaceRoot; target: GitRepoTarget; repository: GitRepository; path: string };

type Loaded =
  | { kind: "text"; segments: MergeSegment[]; revision: string | null; encoding: "utf8" | "utf8_bom" }
  | { kind: "sides"; reason: "binary" | "too_large" | "missing_side"; ours: boolean; theirs: boolean };

const CLEAN_PREVIEW = 6;

function CleanText({ text }: { text: string }) {
  const lines = text.split(/(?<=\n)/);
  const [open, setOpen] = useState(lines.length <= CLEAN_PREVIEW * 2);
  if (open) return <pre className="git-merge-clean">{text}</pre>;
  return <div className="git-merge-clean folded">
    <pre>{lines.slice(0, CLEAN_PREVIEW / 2).join("")}</pre>
    <button type="button" className="button subtle" onClick={() => setOpen(true)}>{t("展开 {count} 行未冲突的内容", { count: lines.length - CLEAN_PREVIEW })}</button>
    <pre>{lines.slice(-CLEAN_PREVIEW / 2).join("")}</pre>
  </div>;
}

export default function MergeEditor({ tab, onDirtyChange }: { tab: MergeTabModel; onDirtyChange: (key: string, dirty: boolean) => void }) {
  const [loaded, setLoaded] = useState<Loaded | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [results, setResults] = useState<string[]>([]);
  const [resolved, setResolved] = useState<boolean[]>([]);
  const [dirty, setDirty] = useState(false);
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState<{ text: string; error: boolean } | null>(null);
  const [reloads, setReloads] = useState(0);
  // ADR0454 §4: the magic wand can be taken back as a whole.
  const [beforeWand, setBeforeWand] = useState<{ results: string[]; resolved: boolean[] } | null>(null);
  const conflictNodes = useRef<(HTMLDivElement | null)[]>([]);
  const relative = rootRelative(tab.repository.repo, tab.repository.scope, tab.path);

  useEffect(() => { onDirtyChange(tab.key, dirty); }, [dirty]); // eslint-disable-line react-hooks/exhaustive-deps
  useEffect(() => {
    let alive = true;
    setLoaded(null); setError(null); setMessage(null);
    (async () => {
      const merge = await gitMergeFile(tab.target, tab.path);
      if (merge.binary || merge.too_large || !merge.merged_base64) {
        return { kind: "sides" as const, reason: merge.binary ? "binary" as const : merge.too_large ? "too_large" as const : "missing_side" as const, ours: !!merge.ours_base64, theirs: !!merge.theirs_base64 };
      }
      let revision: string | null = null;
      let encoding: "utf8" | "utf8_bom" = "utf8";
      if (relative !== null) {
        try {
          const file = await readWorkspaceFile(rootTarget(tab.root), relative);
          if (file?.kind === "text") { revision = file.revision; encoding = file.encoding; }
        } catch (failure) { if (workspaceErrorCode(failure) !== "not_found") throw failure; }
      }
      return { kind: "text" as const, segments: parseMerged(decodeBase64Text(merge.merged_base64)), revision, encoding };
    })().then(value => {
      if (!alive) return;
      setLoaded(value);
      const conflicts = value.kind === "text" ? conflictsOf(value.segments) : [];
      setResults(conflicts.map(conflict => conflict.base));
      setResolved(conflicts.map(() => false));
      setBeforeWand(null);
      setDirty(false);
    }, failure => { if (alive) setError(workspaceErrorCode(failure) === "not_found" ? t("这个文件已经没有冲突。") : t("暂时无法读取冲突的三个版本。")); });
    return () => { alive = false; };
  }, [reloads]); // eslint-disable-line react-hooks/exhaustive-deps

  const conflicts = useMemo(() => loaded?.kind === "text" ? conflictsOf(loaded.segments) : [], [loaded]);
  const remaining = resolved.filter(done => !done).length;
  const set = (index: number, text: string) => {
    setResults(current => current.map((value, i) => i === index ? text : value));
    setResolved(current => current.map((value, i) => i === index ? true : value));
    setDirty(true);
  };
  const apply = (index: number, choice: MergeChoice) => set(index, choose(conflicts[index], choice));
  const applyAll = (choice: MergeChoice) => {
    setResults(conflicts.map(conflict => choose(conflict, choice)));
    setResolved(conflicts.map(() => true));
    setDirty(true);
  };
  const wand = () => {
    const next = [...results], done = [...resolved];
    let count = 0;
    conflicts.forEach((conflict, index) => {
      if (done[index]) return;
      const resolution = autoResolve(conflict);
      if (resolution) { next[index] = resolution.text; done[index] = true; count += 1; }
    });
    if (!count) { setMessage({ text: t("没有可以自动解决的简单冲突。"), error: false }); return; }
    setBeforeWand({ results, resolved });
    setResults(next); setResolved(done); setDirty(true);
    setMessage({ text: t("已自动解决 {count} 处简单冲突（两侧相同、只差空白或只新增导入）。请检查后保存。", { count }), error: false });
  };
  const undoWand = () => {
    if (!beforeWand) return;
    setResults(beforeWand.results); setResolved(beforeWand.resolved); setBeforeWand(null);
    setMessage({ text: t("已撤销自动解决。"), error: false });
  };
  const jump = (forward: boolean) => {
    const nodes = conflictNodes.current.filter((node): node is HTMLDivElement => !!node);
    if (!nodes.length) return;
    const top = nodes[0].parentElement?.scrollTop ?? 0;
    const target = forward ? nodes.find(node => node.offsetTop > top + 4) ?? nodes[0] : [...nodes].reverse().find(node => node.offsetTop < top - 4) ?? nodes[nodes.length - 1];
    target.scrollIntoView({ block: "start" });
  };
  const save = async (markResolved: boolean) => {
    if (loaded?.kind !== "text" || relative === null || busy) return;
    setBusy(true); setMessage(null);
    try {
      const text = joinResult(loaded.segments, results);
      if (loaded.revision === null) throw new Error("missing");
      const written = await writeFile(rootTarget(tab.root), relative, loaded.revision, utf8Base64(text).base64, loaded.encoding);
      setLoaded({ ...loaded, revision: written.revision });
      setDirty(false);
      if (markResolved) {
        const result = await gitIntegrate(tab.target, { kind: "mark_resolved", paths: [tab.path] });
        setMessage(result.outcome === "succeeded" ? { text: t("已保存并标记为已解决。"), error: false } : { text: result.output || t("Git 操作失败。"), error: true });
      } else setMessage({ text: t("已保存。"), error: false });
    } catch (failure) {
      setMessage({ text: workspaceErrorCode(failure) === "conflict" ? t("文件已在外部修改，请重新读取后再保存。") : gitWriteError(failure), error: true });
    } finally {
      setBusy(false);
      notifyWorkspaceChanged();
    }
  };
  const takeSide = async (kind: "take_ours" | "take_theirs") => {
    setBusy(true); setMessage(null);
    try {
      const result = await gitIntegrate(tab.target, { kind, paths: [tab.path] });
      setMessage(result.outcome === "succeeded" ? { text: t("已解决。"), error: false } : { text: result.output || t("Git 操作失败。"), error: true });
    } catch (failure) { setMessage({ text: gitWriteError(failure), error: true }); }
    finally { setBusy(false); notifyWorkspaceChanged(); }
  };

  let conflictIndex = -1;
  return <section className="git-merge" onKeyDown={fontSizeKeyDown} aria-label={t("合并「{name}」", { name: tab.path })}>
    <div className="git-merge-toolbar" role="toolbar" aria-label={t("合并工具栏")}>
      {loaded?.kind === "text" ? <>
        <span className="git-merge-count" role="status">{conflicts.length ? t("{total} 处冲突，还剩 {left} 处", { total: conflicts.length, left: remaining }) : t("没有需要手动处理的冲突")}</span>
        {/* ADR0463: icons for navigation and the safe auto-resolve; bulk choices are in "More actions";
            "Save and mark resolved" stays the one labelled final action. */}
        <ToolbarIcon icon="chevron" className="git-diff-prev" label={t("上一处冲突")} disabled={!conflicts.length} onClick={() => jump(false)} />
        <ToolbarIcon icon="chevron" className="git-diff-next" label={t("下一处冲突")} disabled={!conflicts.length} onClick={() => jump(true)} />
        <ToolbarIcon icon="wand" label={t("自动解决简单冲突")} title={`${t("自动解决简单冲突")}：${t("只处理确定的情况：两侧相同、只差空白、一侧未改或只新增导入")}`} disabled={!remaining} onClick={wand} />
        {beforeWand ? <ToolbarIcon icon="undo" label={t("撤销自动解决")} onClick={undoWand} /> : null}
        <span className="git-diff-spacer" />
        <FontSizeControl />
        <ToolbarIcon icon="save" className={dirty ? "is-dirty" : ""} label={t("保存")} disabled={busy || !dirty} onClick={() => void save(false)} />
        <button type="button" className={`button ${remaining ? "subtle" : "primary"}`} disabled={busy} title={remaining ? t("还有未处理的冲突，保存后它们保留基础版本") : undefined} onClick={() => void save(true)}>{t("保存并标记已解决")}</button>
      </> : null}
      <ToolbarMenu>
        {loaded?.kind === "text" ? <>
          <ToolbarMenuItem icon="check" label={t("全部采纳当前")} disabled={!conflicts.length} onClick={() => applyAll("ours")} />
          <ToolbarMenuItem icon="check" label={t("全部采纳传入")} disabled={!conflicts.length} onClick={() => applyAll("theirs")} />
        </> : null}
        <ToolbarMenuItem icon="refresh" label={t("重新读取")} disabled={busy} onClick={() => setReloads(value => value + 1)} />
      </ToolbarMenu>
    </div>
    {message ? <p className={`field-hint git-hint${message.error ? " git-error" : ""}`} role={message.error ? "alert" : "status"}>{message.text}</p> : null}
    {error ? <p className="field-hint git-hint git-error" role="alert">{error}</p> : null}
    {!loaded && !error ? <p className="field-hint git-hint" role="status">{t("正在读取…")}</p> : null}
    {loaded?.kind === "sides" ? <div className="git-merge-sides">
      <p>{loaded.reason === "binary" ? t("这是二进制文件，只能选择保留其中一方。") : loaded.reason === "too_large" ? t("文件过大，只能选择保留其中一方。") : !loaded.ours ? t("当前分支删除了这个文件，传入的一方修改了它。") : t("传入的一方删除了这个文件，当前分支修改了它。")}</p>
      <div className="git-confirm-actions">
        <button type="button" className="button subtle" disabled={busy || !loaded.ours} onClick={() => void takeSide("take_ours")}>{t("保留当前的版本")}</button>
        <button type="button" className="button subtle" disabled={busy || !loaded.theirs} onClick={() => void takeSide("take_theirs")}>{t("保留传入的版本")}</button>
      </div>
    </div> : null}
    {loaded?.kind === "text" ? <div className="git-merge-body">
      <div className="git-merge-columns git-merge-heading" aria-hidden="true"><span>{t("当前（ours）")}</span><span>{t("结果")}</span><span>{t("传入（theirs）")}</span></div>
      {loaded.segments.map((segment, position) => {
        if (segment.kind === "clean") return <CleanText key={`clean:${position}`} text={segment.text} />;
        const index = ++conflictIndex;
        return <div key={`conflict:${position}`} ref={node => { conflictNodes.current[index] = node; }} className={`git-merge-columns git-merge-conflict${resolved[index] ? " resolved" : ""}`} role="group" aria-label={t("冲突 {index}", { index: index + 1 })}>
          <div className="git-merge-side">
            <pre>{segment.ours || t("（无内容）")}</pre>
            <button type="button" className="button subtle" onClick={() => apply(index, "ours")}>{t("采纳当前 →")}</button>
          </div>
          <div className="git-merge-result">
            <textarea aria-label={t("冲突 {index} 的结果", { index: index + 1 })} spellCheck={false} value={results[index] ?? ""} rows={Math.max(2, (results[index] ?? "").split("\n").length)}
              onChange={event => set(index, event.target.value)} />
            <div className="git-merge-actions">
              <button type="button" className="button subtle" onClick={() => apply(index, "ours_then_theirs")}>{t("两侧都要（当前在前）")}</button>
              <button type="button" className="button subtle" onClick={() => apply(index, "theirs_then_ours")}>{t("两侧都要（传入在前）")}</button>
              <button type="button" className="button subtle" onClick={() => apply(index, "base")}>{t("恢复基础版本")}</button>
            </div>
          </div>
          <div className="git-merge-side">
            <pre>{segment.theirs || t("（无内容）")}</pre>
            <button type="button" className="button subtle" onClick={() => apply(index, "theirs")}>{t("← 采纳传入")}</button>
          </div>
        </div>;
      })}
    </div> : null}
  </section>;
}
