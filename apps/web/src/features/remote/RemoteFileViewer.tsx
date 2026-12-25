import { useEffect, useRef, useState } from "react";
import { LazyMessageMarkdown as MessageMarkdown } from "../../components/LazyMessageMarkdown";
import { Modal, Notice, copyText, type Announce } from "../../components/ui";
import { translate as t } from "../../i18n";
import { FontSizeControl, useEditorFontSize } from "../workbench/FontSizeControl";
import { RemoteHttpError, relayMode, remoteErrorMessage, remoteRequest, type RemoteFileChunk, type RemoteFileLocation, type RemoteFileView } from "./remote";

type Loaded = { path: string; view: RemoteFileView } | { path: string; error: string } | null;

function formatSize(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / 1024 / 1024).toFixed(1)} MB`;
}

const MARKDOWN = /\.(?:md|markdown)$/i;
/** ADR0504: a relay video is assembled in phone memory, so it has a ceiling. */
export const RELAY_VIDEO_MAX_BYTES = 200 * 1024 * 1024;
const outdated = (reason: unknown) => reason instanceof RemoteHttpError && [404, 405, 501].includes(reason.status);
const fileUri = (route: string, path: string) => `${route}?path=${encodeURIComponent(path)}`;

function decodeBase64(data: string): Uint8Array<ArrayBuffer> {
  const binary = atob(data);
  const bytes = new Uint8Array(binary.length);
  for (let index = 0; index < binary.length; index++) bytes[index] = binary.charCodeAt(index);
  return bytes;
}

/**
 * ADR0504: direct entrances stream with byte ranges; the relay only carries JSON, so the video
 * is fetched in chunks after the user asks and played from a local blob released on close.
 */
function RemoteVideo({ path, view }: { path: string; view: RemoteFileView }) {
  const relay = relayMode();
  const [failed, setFailed] = useState(false);
  const [download, setDownload] = useState<{ received: number; url?: string; error?: string } | null>(null);
  const current = useRef<{ controller?: AbortController; url?: string }>({});
  useEffect(() => () => {
    current.current.controller?.abort();
    if (current.current.url) URL.revokeObjectURL(current.current.url);
  }, []);
  const failure = failed ? <Notice tone="warning">{relay ? t("无法播放此视频：格式可能不受手机浏览器支持；若刚更新电脑客户端，请在电脑上重新部署 Cloudflare 中继后重试。") : t("无法播放此视频：格式可能不受手机浏览器支持，请在电脑上打开。")}</Notice> : null;
  const player = (src: string) => <>
    {failure}
    {!failed ? <video className="remote-file-video" src={src} controls playsInline preload="metadata" onError={() => setFailed(true)} /> : null}
  </>;
  if (!relay) return player(fileUri("/v1/files/stream", path));
  if (view.size > RELAY_VIDEO_MAX_BYTES) return <Notice tone="warning">{t("视频较大（{size}），经中继无法在手机播放；请改用局域网或 Tailscale 入口，或在电脑上打开。", { size: formatSize(view.size) })}</Notice>;
  if (download?.url) return player(download.url);
  const load = async () => {
    current.current.controller?.abort();
    const controller = new AbortController();
    current.current.controller = controller;
    setDownload({ received: 0 });
    const parts: Uint8Array<ArrayBuffer>[] = [];
    let offset = 0;
    try {
      while (offset < view.size) {
        const chunk = await remoteRequest<RemoteFileChunk>(`${fileUri("/v1/files/chunk", path)}&offset=${offset}`, undefined, controller.signal);
        if (controller.signal.aborted) return;
        if (chunk.size !== view.size || chunk.offset !== offset || !chunk.data) throw new Error("changed");
        const bytes = decodeBase64(chunk.data);
        parts.push(bytes);
        offset += bytes.length;
        setDownload({ received: offset });
      }
      const url = URL.createObjectURL(new Blob(parts, { type: view.mime }));
      current.current.url = url;
      setDownload({ received: offset, url });
    } catch (reason) {
      if (controller.signal.aborted) return;
      setDownload({ received: offset, error: reason instanceof Error && reason.message === "changed" ? t("视频在读取过程中发生变化，请重试。") : remoteErrorMessage(reason) });
    }
  };
  if (download && !download.error) return <p className="remote-file-status" role="status">{t("正在通过中继加载视频… {received} / {size}", { received: formatSize(download.received), size: formatSize(view.size) })}</p>;
  return <>
    {download?.error ? <Notice tone="danger">{download.error}</Notice> : null}
    <p className="remote-file-status">{t("经 Cloudflare 中继需先完整下载视频（{size}）再播放。", { size: formatSize(view.size) })}</p>
    <button type="button" className="button" onClick={() => void load()}>{download?.error ? t("重试") : t("加载并播放")}</button>
  </>;
}

/**
 * ADR0491: reads one local file only after the user opened it; content lives in this view only.
 * ADR0504: with several candidates (a relative path), the Service first names the one that exists.
 */
export function RemoteFileViewer({ candidates, onClose, announce }: { candidates: readonly string[]; onClose: () => void; announce: Announce }) {
  const [loaded, setLoaded] = useState<Loaded>(null);
  const key = candidates.join("\n");
  useEffect(() => {
    const controller = new AbortController();
    const list = key.split("\n");
    let path = list[0];
    const fail = (reason: unknown) => {
      if (!controller.signal.aborted) setLoaded({ path, error: outdated(reason) ? t("当前服务不支持查看文件，请更新电脑客户端。") : remoteErrorMessage(reason) });
    };
    setLoaded(null);
    void (async () => {
      if (list.length > 1) {
        try {
          const location = await remoteRequest<RemoteFileLocation>("/v1/files/locate", { candidates: list }, controller.signal);
          if (controller.signal.aborted) return;
          if (!location.path) {
            setLoaded({ path, view: { name: "", size: 0, kind: "unavailable" } });
            return;
          }
          path = location.path;
        } catch (reason) {
          // A Service without the locate route still reads the session-relative path as before.
          if (!outdated(reason)) return fail(reason);
        }
      }
      try {
        const view = await remoteRequest<RemoteFileView>(fileUri("/v1/files", path), undefined, controller.signal);
        if (!controller.signal.aborted) setLoaded({ path, view });
      } catch (reason) {
        fail(reason);
      }
    })();
    return () => controller.abort();
  }, [key]);
  const fontSize = useEditorFontSize();
  const path = loaded?.path ?? candidates[0];
  const view = loaded && "view" in loaded ? loaded.view : null;
  const name = view?.name || path.split(/[\\/]/).filter(Boolean).at(-1) || path;
  return <Modal title={name} onClose={onClose} className="remote-file-viewer" dismissOnEscape>
    <div className="remote-file-path"><code>{path}</code>{view?.kind === "text" ? <FontSizeControl touch /> : null}<button type="button" className="text-button" onClick={() => void copyText(path, announce)}>{t("复制路径")}</button></div>
    <div className="remote-file-body" style={{ "--editor-font-size": `${fontSize}px` } as React.CSSProperties}>
      {!loaded ? <p className="remote-file-status" role="status">{t("正在读取文件…")}</p> : null}
      {loaded && "error" in loaded ? <Notice tone="danger">{loaded.error}</Notice> : null}
      {view?.kind === "image" && view.mime && view.data ? <img src={`data:${view.mime};base64,${view.data}`} alt={view.name} /> : null}
      {view?.kind === "video" ? <RemoteVideo key={path} path={path} view={view} /> : null}
      {view?.kind === "text" ? <>
        {view.truncated ? <Notice tone="warning">{t("文件较大，只显示前 512KB。")}</Notice> : null}
        {MARKDOWN.test(view.name) ? <div className="remote-file-markdown"><MessageMarkdown text={view.text ?? ""} announce={announce} /></div> : <pre className="remote-file-text">{view.text}</pre>}
      </> : null}
      {view?.kind === "binary" ? <Notice tone="warning">{t("手机不支持查看此类文件（{size}），请在电脑上打开。", { size: formatSize(view.size) })}</Notice> : null}
      {view?.kind === "too_large" ? <Notice tone="warning">{t("图片超过 5MB（{size}），手机不支持查看，请在电脑上打开。", { size: formatSize(view.size) })}</Notice> : null}
      {view?.kind === "unavailable" ? <Notice tone="warning">{candidates.length > 1 ? t("文件不存在或无法读取（已在 {count} 个可能位置查找）。", { count: candidates.length }) : t("文件不存在或无法读取。")}</Notice> : null}
    </div>
  </Modal>;
}
