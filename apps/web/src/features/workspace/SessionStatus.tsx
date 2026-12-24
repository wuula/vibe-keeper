import { useEffect, useId, useRef, useState } from "react";
import { Icon, statusLabels } from "../../components/ui";
import { translate as t } from "../../i18n";
import type { SessionSummary, ToolKind } from "../../lib/model";
import { configFilename, sessionModelConfigLabel } from "../model-configs/SessionModelConfig";

/** ADR0483: one row of the title-bar status list. New states are added as more rows, not new icons. */
export type StatusItem = { key: string; label: string; value: string; detail?: string; tone?: StatusTone };
export type StatusTone = "ok" | "neutral" | "warning" | "danger";
const toneRank: Record<StatusTone, number> = { ok: 0, neutral: 0, warning: 1, danger: 2 };

export function worstTone(items: StatusItem[]): StatusTone {
  return items.reduce<StatusTone>((worst, item) => toneRank[item.tone ?? "neutral"] > toneRank[worst] ? item.tone! : worst, "ok");
}

/** The states a terminal or session shows in its title bar; any of them may be absent. */
export function sessionStatusItems({ tool, session, configName, offline = false }: { tool?: ToolKind | null; session?: SessionSummary; configName?: string; offline?: boolean }): StatusItem[] {
  const items: StatusItem[] = [];
  if (session) {
    const status = session.status;
    items.push({ key: "status", label: t("运行状态"), value: statusLabels()[status], tone: status === "failed" ? "danger" : status === "unknown" ? "warning" : status === "working" ? "ok" : "neutral" });
  } else {
    items.push({ key: "status", label: t("运行状态"), value: t("尚未关联原生会话"), tone: "neutral" });
  }
  const configTool = tool ?? session?.tool ?? null;
  if (session) {
    // ADR0484: the same short label the session list shows, no launch details.
    const value = configName ?? sessionModelConfigLabel(session.launchConfig, session.sessionConfig);
    items.push({ key: "config", label: t("配置"), value, tone: session.sessionConfig?.source === "unavailable" ? "warning" : "neutral" });
    const file = configTool ? configFilename(configTool) : "";
    if (session.sessionConfig?.source === "external" && session.sessionConfig.switched_after_creation) {
      items.push({ key: "config-file", label: t("配置文件"), value: t("切换后创建"), tone: "warning",
        detail: t("{explanation} 检查文件：{file}。", { explanation: t("创建此会话前检测到配置被外部工具切换。该配置不受 Vibe 配置列表管理。"), file }) });
    } else if (!session.sessionConfig && (session.configFileState === "changed" || session.configFileState === "unavailable" || (offline || session.stale) && !!session.configFileState)) {
      const stale = offline || !!session.stale;
      const changed = !stale && session.configFileState === "changed";
      const explanation = changed ? t("此会话关联的配置文件已修改，尚未确认当前会话是否已使用新配置。")
        : stale ? t("会话数据已过期，恢复连接后会重新检查配置文件。") : t("暂时无法可靠检查此会话的配置文件，请稍后刷新。");
      items.push({ key: "config-file", label: t("配置文件"), value: changed ? t("配置文件已变更") : t("无法检测配置"), tone: "warning", detail: t("{explanation} 检查文件：{file}。", { explanation, file }) });
    }
    if (session.canGuard !== false && !session.notStarted) {
      const paused = session.guardState === "paused";
      items.push({ key: "guard", label: t("守护"), value: !session.guardEnabled ? t("未开启") : paused ? t("已暂停") : t("已开启"), tone: paused ? "warning" : session.guardEnabled ? "ok" : "neutral" });
    }
  } else if (configName) {
    items.push({ key: "config", label: t("配置"), value: configName, tone: "neutral" });
  }
  if (offline || session?.stale) items.push({ key: "data", label: t("数据"), value: t("会话数据已过期"), tone: "warning" });
  return items;
}

/** ADR0483: a single status icon in the title bar; its colour follows the most serious state and
 * clicking it lists every state. */
export function SessionStatusButton({ items }: { items: StatusItem[] }) {
  const [open, setOpen] = useState(false);
  const root = useRef<HTMLSpanElement>(null);
  const panelId = useId();
  useEffect(() => {
    if (!open) return;
    const close = (event: PointerEvent) => { if (!root.current?.contains(event.target as Node)) setOpen(false); };
    // Escape closes the list wherever focus is (WebKit does not focus a clicked button), and is consumed
    // so it never reaches a focused terminal as input.
    const escape = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      event.preventDefault(); event.stopPropagation();
      const inside = root.current?.contains(document.activeElement);
      setOpen(false);
      if (inside) root.current?.querySelector("button")?.focus();
    };
    document.addEventListener("pointerdown", close, true);
    document.addEventListener("keydown", escape, true);
    return () => { document.removeEventListener("pointerdown", close, true); document.removeEventListener("keydown", escape, true); };
  }, [open]);
  if (!items.length) return null;
  const tone = worstTone(items);
  return <span ref={root} className="session-status">
    <button type="button" className={`session-status-button ${tone}`} aria-label={t("状态")} title={t("状态")} aria-expanded={open} aria-controls={panelId} onClick={() => setOpen(value => !value)}>
      <Icon name="info" /><i aria-hidden="true" />
    </button>
    {open ? <div id={panelId} className="session-status-panel" role="dialog" aria-label={t("状态")}>
      <dl>{items.map(item => <div key={item.key} className={item.tone ?? "neutral"}>
        <dt>{item.label}</dt><dd><span>{item.value}</span>{item.detail ? <small>{item.detail}</small> : null}</dd>
      </div>)}</dl>
    </div> : null}
  </span>;
}
