import { useEffect, useState } from "react";
import { translate as t } from "../../i18n";
import { readConversation } from "../../lib/bridge";
import type { SessionSummary } from "../../lib/model";
import type { UuidTarget } from "../workspace/api";
import { ReplyPreviews, replyPreviewExcerpt, type ReplyPreviewExcerpt } from "./replyPreviews";

const previews = new ReplyPreviews();

/** Both catalog surfaces share one bounded queue and cache. */
export function useReplyPreview(session: SessionSummary | undefined, target: UuidTarget | undefined, available: boolean, refreshKey: number, identity?: string) {
  const source = available && session && !session.stale ? session : undefined;
  const key = source ? JSON.stringify([identity, source.id, target, source.updatedLabel, source.nativeTurnId, source.status, source.notStarted, refreshKey]) : "";
  return useExcerptText(key, source ? () => readConversation(source.id, target).then(record => replyPreviewExcerpt(record, source.id)) : undefined);
}

/**
 * The row's second line for one source identity. An empty key means no readable source.
 * ADR0494: the mini window passes a loader that returns the Desktop-made excerpt directly.
 */
export function useExcerptText(key: string, load: (() => Promise<ReplyPreviewExcerpt>) | undefined) {
  const [reply, setReply] = useState<{ key: string; excerpt: ReplyPreviewExcerpt; failed?: boolean }>();
  useEffect(() => {
    if (!key || !load) return;
    const controller = new AbortController();
    // Let an immediately discarded mount cancel before starting any I/O.
    queueMicrotask(() => {
      if (controller.signal.aborted) return;
      void previews.readExcerpt(key, load, controller.signal)
        .then(excerpt => { if (!controller.signal.aborted) setReply({ key, excerpt }); })
        .catch(() => { if (!controller.signal.aborted) setReply({ key, excerpt: null, failed: true }); });
    });
    return () => controller.abort();
  }, [key]);
  if (!key || !load) return t("暂无回复");
  if (reply?.key !== key) return t("正在读取回复…");
  if (reply.failed) return t("回复暂时无法读取");
  if (!reply.excerpt) return t("暂无回复");
  return reply.excerpt.role === "user" ? t("提问：{text}", { text: reply.excerpt.text }) : reply.excerpt.text;
}
