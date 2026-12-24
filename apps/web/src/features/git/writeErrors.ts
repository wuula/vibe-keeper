import { translate as t } from "../../i18n";
import { workspaceErrorCode } from "../workspace/api";

/** User-facing text for a failed Git write; nothing is retried automatically. */
export function gitWriteError(error: unknown): string {
  switch (workspaceErrorCode(error)) {
    case "stale_target": return t("暂存区已经变化，请刷新后重试。");
    case "conflict": return t("仓库在这之后有了其他变化，无法安全执行；请先刷新查看。");
    case "forbidden": return t("这个工作空间文件夹只是仓库的一部分，不能执行写操作。");
    case "outcome_unknown": return t("操作结果未知，已重新读取状态；不会自动重试。");
    case "invalid_request": return t("请求无效，请刷新后重试。");
    default: return t("Git 操作失败，请稍后重试。");
  }
}
