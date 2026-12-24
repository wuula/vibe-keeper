import { Children, isValidElement, memo, type ReactNode } from "react";
import Markdown from "react-markdown";
import remarkGfm from "remark-gfm";
import { copyText, CopyButton } from "./ui";
import { MermaidDiagram } from "./MermaidDiagram";
import { translate as t } from "../i18n";
import { LOCAL_PATH_PREFIX, linkPath, localPathFromUrl, remarkLocalPaths } from "./localPaths";

function mermaidSource(children: ReactNode): string | null {
  const first = Children.toArray(children)[0];
  if (!isValidElement<{ className?: string; children?: ReactNode }>(first)) return null;
  if (typeof first.props.className === "string" && /\blanguage-mermaid\b/i.test(first.props.className)) {
    return codeText(first.props.children).trim();
  }
  return null;
}


function codeText(children: ReactNode): string {
  return Children.toArray(children).map((child) => typeof child === "string" || typeof child === "number" ? String(child) : isValidElement<{ children?: ReactNode }>(child) ? codeText(child.props.children) : "").join("");
}

export function safeMessageUrl(url: string): string {
  // Links are explicit user navigation. Relative paths could target local application routes.
  return /^(https?:\/\/|mailto:)/i.test(url) ? url : "";
}

/** ADR0491: with `onOpenPath`, local paths stay as links the user can open; web links are unchanged. */
function localMessageUrl(url: string): string {
  if (url.startsWith(LOCAL_PATH_PREFIX)) return url;
  const safe = safeMessageUrl(url);
  if (safe) return safe;
  const path = linkPath(url);
  return path ? LOCAL_PATH_PREFIX + encodeURIComponent(path) : "";
}

const PLAIN_PLUGINS = [remarkGfm];
const LOCAL_PLUGINS = [remarkGfm, remarkLocalPaths];

export const MessageMarkdown = memo(function MessageMarkdown({ text, announce, onOpenPath }: { text: string; announce: (message: string) => void; onOpenPath?: (path: string) => void }) {
  const open = (path: string | null) => path && onOpenPath ? () => onOpenPath(path) : undefined;
  return <div className="message-markdown"><Markdown remarkPlugins={onOpenPath ? LOCAL_PLUGINS : PLAIN_PLUGINS} skipHtml urlTransform={onOpenPath ? localMessageUrl : safeMessageUrl} components={{
    a: ({ children, href }) => {
      const openPath = open(localPathFromUrl(href));
      if (openPath) return <button type="button" className="markdown-local-path" title={t("在手机上查看文件")} onClick={openPath}>{children}</button>;
      return href ? <a href={href} target="_blank" rel="noopener noreferrer">{children}</a> : <span>{children}</span>;
    },
    img: ({ alt, src }) => {
      const label = <>{t("[图片")}{alt ? `：${alt}` : ""}]</>;
      const openPath = open(localPathFromUrl(typeof src === "string" ? src : undefined));
      return openPath ? <button type="button" className="markdown-image-placeholder markdown-local-path" title={t("在手机上查看文件")} onClick={openPath}>{label}</button> : <span className="markdown-image-placeholder">{label}</span>;
    },
    pre: ({ children }) => {
      const mermaid = mermaidSource(children);
      if (mermaid) return <MermaidDiagram source={mermaid} announce={announce} />;
      return <div className="markdown-code"><div className="markdown-code-toolbar"><span>{t("代码")}</span><CopyButton className="compact" label={t("复制代码")} copy={() => copyText(codeText(children), announce)} /></div><pre>{children}</pre></div>;
    },
    table: ({ children }) => <div className="markdown-table"><table>{children}</table></div>,
  }}>{text}</Markdown></div>;
});
