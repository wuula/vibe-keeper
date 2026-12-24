import { lazy, Suspense, type ComponentProps } from "react";

/**
 * ADR0521: the phone page renders Markdown through this lazy wrapper, so the Markdown stack is not
 * part of its first screen. Until it loads, the text shows as plain preformatted text inside the
 * same `.message-markdown` container (reply indicators keep finding their leaf).
 */
const loadMarkdown = () => import("./MessageMarkdown");
const Markdown = lazy(() => loadMarkdown().then((module) => ({ default: module.MessageMarkdown })));

/** Fetch the renderer ahead of use, e.g. once the first screen is idle. */
export function prefetchMessageMarkdown(): void {
  void loadMarkdown().catch(() => undefined);
}

export function LazyMessageMarkdown(props: ComponentProps<typeof import("./MessageMarkdown").MessageMarkdown>) {
  return <Suspense fallback={<div className="message-markdown"><p className="markdown-pending" style={{ whiteSpace: "pre-wrap" }}>{props.text}</p></div>}><Markdown {...props} /></Suspense>;
}
