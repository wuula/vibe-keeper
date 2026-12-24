import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { LazyMessageMarkdown as MessageMarkdown } from "../../components/LazyMessageMarkdown";
import { translate as t } from "../../i18n";


/** Animate only appended, already received text. Mounting a history snapshot never replays it. */
export function ReplyBody({ text, replying, announce, onReveal, onOpenPath }: {
  text: string; replying: boolean; announce: (message: string) => void; onReveal: () => void; onOpenPath?: (path: string) => void;
}) {
  const [shown, setShown] = useState(text);
  const current = useRef(text);
  const [reduced, setReduced] = useState(() => window.matchMedia("(prefers-reduced-motion: reduce)").matches);
  useEffect(() => {
    const media = window.matchMedia("(prefers-reduced-motion: reduce)");
    const changed = () => setReduced(media.matches);
    media.addEventListener("change", changed);
    return () => media.removeEventListener("change", changed);
  }, []);
  useEffect(() => {
    if (!replying || reduced || !text.startsWith(current.current)) {
      current.current = text;
      setShown(text);
      return;
    }
    const prefix = current.current;
    const added = Array.from(text.slice(prefix.length));
    if (!added.length) return;
    const step = Math.max(1, Math.ceil(added.length / 25));
    let count = 0;
    const timer = window.setInterval(() => {
      count = Math.min(added.length, count + step);
      current.current = prefix + added.slice(0, count).join("");
      setShown(current.current);
      if (count === added.length) window.clearInterval(timer);
    }, 40);
    return () => window.clearInterval(timer);
  }, [text, replying, reduced]);
  const visible = !replying || reduced || !text.startsWith(shown) ? text : shown;
  const body = useRef<HTMLDivElement>(null);
  // Locate the last rendered Markdown leaf, so dots follow paragraphs, list items and code.
  useLayoutEffect(() => {
    const node = body.current;
    if (!node) return;
    const leaves = node.querySelectorAll(".message-markdown p, .message-markdown li, .message-markdown h1, .message-markdown h2, .message-markdown h3, .message-markdown h4, .message-markdown h5, .message-markdown h6, .message-markdown pre, .message-markdown td, .message-markdown th");
    const tail = leaves.item(leaves.length - 1) ?? node.querySelector(".message-markdown");
    if (replying) tail?.setAttribute("data-reply-tail", "");
    return () => tail?.removeAttribute("data-reply-tail");
  });
  // Markdown leaves can remount on other renders; repairing their indicator must not scroll.
  useLayoutEffect(onReveal, [visible, replying, onReveal]);
  return <div ref={body} className="chat-bubble-text" role={replying ? "status" : undefined} aria-label={replying ? t("回复生成中") : undefined} aria-live="off">
    {visible ? <MessageMarkdown text={visible} announce={announce} onOpenPath={onOpenPath} /> : replying ? <span className="reply-ellipsis" aria-hidden="true" /> : null}
  </div>;
}
