import { useEffect, useState, type ReactNode } from "react";
import { IconButton } from "../../components/ui";
import { translate as t } from "../../i18n";
import { readFileWindow, searchFileLines, type FileLineMatch, type FileWindow, type WorkspaceTarget } from "../workspace/api";

const PAGE_LINES = 300;

/**
 * ADR0462 (M12-T18): bounded streaming viewer for oversized (>5 MiB) text files. Reads only one
 * window of lines at a time and runs line search on the Rust Service side.
 */
export function LargeFileViewer({ target, relative, sizeLabel, openActions }: {
  target: WorkspaceTarget;
  relative: string;
  sizeLabel: string;
  openActions: ReactNode;
}) {
  const [startLine, setStartLine] = useState(1);
  const [jumpInput, setJumpInput] = useState("1");
  const [windowData, setWindowData] = useState<FileWindow | null>(null);
  const [loading, setLoading] = useState(true);
  const [failed, setFailed] = useState(false);
  const [query, setQuery] = useState("");
  const [matchCase, setMatchCase] = useState(false);
  const [regex, setRegex] = useState(false);
  const [searching, setSearching] = useState(false);
  const [matches, setMatches] = useState<FileLineMatch[] | null>(null);
  const [truncated, setTruncated] = useState(false);
  const [highlightLine, setHighlightLine] = useState<number | null>(null);

  useEffect(() => {
    let alive = true;
    setLoading(true); setFailed(false);
    void readFileWindow(target, relative, startLine, PAGE_LINES).then(
      data => { if (alive) { setWindowData(data); setLoading(false); } },
      () => { if (alive) { setFailed(true); setLoading(false); } },
    );
    return () => { alive = false; };
  }, [target, relative, startLine]);

  const jumpTo = (line: number) => {
    const safe = Math.max(1, Math.floor(line));
    setStartLine(safe);
    setJumpInput(String(safe));
    setHighlightLine(safe);
  };

  const runSearch = async () => {
    if (!query.trim() || searching) return;
    setSearching(true);
    try {
      const result = await searchFileLines(target, relative, query.trim(), matchCase, regex, 200);
      setMatches(result.matches);
      setTruncated(result.truncated);
    } catch {
      setMatches([]);
      setTruncated(false);
    } finally {
      setSearching(false);
    }
  };

  if (windowData?.binary) {
    return <div className="file-viewer-unsupported">
      <p>{t("文件过大（{size}）且为二进制格式，不支持流式文本查看。", { size: sizeLabel })}</p>
      <div className="file-viewer-actions">{openActions}</div>
    </div>;
  }

  return <div className="large-file-viewer" aria-label={t("大文件流式查看器")}>
    <div className="large-file-toolbar">
      <span className="large-file-badge">{t("大文件流式只读 · {size}", { size: sizeLabel })}</span>
      <IconButton icon="chevron-left" className="compact" label={t("上一页")} disabled={loading || startLine <= 1} onClick={() => jumpTo(Math.max(1, startLine - PAGE_LINES))} />
      <span className="large-file-range">{windowData ? t("第 {start}–{end} 行", { start: windowData.start_line, end: windowData.end_line }) : "…"}</span>
      <IconButton icon="arrow" className="compact" label={t("下一页")} disabled={loading || !windowData?.has_more} onClick={() => jumpTo(startLine + PAGE_LINES)} />
      <form className="large-file-jump" onSubmit={event => { event.preventDefault(); const n = Number(jumpInput); if (Number.isFinite(n) && n >= 1) jumpTo(n); }}>
        <input type="number" min={1} aria-label={t("跳转到行")} value={jumpInput} onChange={event => setJumpInput(event.target.value)} />
        <button type="submit" className="button subtle">{t("跳转")}</button>
      </form>
      <span className="workspace-toolbar-spacer" />
      <div className="large-file-open-actions">{openActions}</div>
    </div>
    <form className="large-file-search" onSubmit={event => { event.preventDefault(); void runSearch(); }}>
      <input type="search" maxLength={256} aria-label={t("在大文件中搜索")} placeholder={t("在大文件中流式搜索（按 Enter 执行）")} value={query} onChange={event => setQuery(event.target.value)} />
      <label><input type="checkbox" checked={matchCase} onChange={event => setMatchCase(event.target.checked)} />Aa</label>
      <label><input type="checkbox" checked={regex} onChange={event => setRegex(event.target.checked)} />.*</label>
      <button type="submit" className="button subtle" disabled={searching || !query.trim()}>{searching ? t("正在搜索…") : t("搜索")}</button>
    </form>
    {matches !== null ? <div className="large-file-matches">
      <p className="field-hint">{matches.length ? t("找到 {count} 处命中{extra}", { count: matches.length, extra: truncated ? t("（已截断）") : "" }) : t("没有找到结果。")}</p>
      {matches.length ? <ul>{matches.map((m, idx) => <li key={`${m.line}:${m.column}:${idx}`}>
        <button type="button" className="text-button" onClick={() => jumpTo(Math.max(1, m.line - 10))}><code>L{m.line}</code> {m.preview}</button>
      </li>)}</ul> : null}
    </div> : null}
    {failed ? <p className="field-hint">{t("读取大文件窗口失败，请重试。")}</p>
      : loading && !windowData ? <p className="field-hint">{t("正在读取文件窗口…")}</p>
      : windowData ? <pre className="large-file-lines">{windowData.lines.map((line, index) => {
        const lineNo = windowData.start_line + index;
        return <div key={lineNo} className={`large-file-line${highlightLine === lineNo ? " is-highlighted" : ""}`}>
          <span className="large-file-lineno">{lineNo}</span>
          <span className="large-file-text">{line || " "}</span>
        </div>;
      })}</pre> : null}
  </div>;
}
