import { translate as t } from "../../i18n";

export function CompletionBadge() {
  return <span className="completion-badge" title={t("回复完成 · 未查看")}>{t("未查看")}</span>;
}
