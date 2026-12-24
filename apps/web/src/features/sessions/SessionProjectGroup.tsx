import { useId, type ReactNode, type DragEventHandler } from "react";
import { Icon } from "../../components/ui";
import { translate as t, translateCount as tCount } from "../../i18n";


export function SessionProjectGroup({ path, total, visible, collapsed, onToggle, unit = "session", children, compact, displayName, actions, onDragOver, onDrop, draggingOver }: { path: string; total: number; visible: number; collapsed: boolean; onToggle: () => void; unit?: "session" | "terminal" | "item"; children: ReactNode; compact?: boolean; displayName?: string; actions?: ReactNode; onDragOver?: DragEventHandler; onDrop?: DragEventHandler; draggingOver?: boolean }) {
  const contentId = useId();
  const name = displayName || path.split(/[\\/]/).filter(Boolean).at(-1) || path || t("未提供项目路径");
  const countLabel = unit === "item" ? tCount("{count} 项", total) : unit === "terminal" ? tCount("{count} 个终端", total) : tCount("{count} 个会话", total);
  return <section className={`session-project-group${compact ? " compact-project-group" : ""}${draggingOver ? " drag-over" : ""}`} aria-label={path || t("未提供项目路径")} onDragOver={onDragOver} onDrop={onDrop}>
    <h3 className="session-project-heading">
      <button type="button" className="session-project-toggle" title={path || t("未提供项目路径")} aria-label={t("{action}项目 {path}", { action: collapsed ? t("展开") : t("收起"), path: path || t("未提供项目路径") })} aria-expanded={!collapsed} aria-controls={contentId} onClick={onToggle}>
        <span className="session-project-icon"><Icon name="folder" /></span>
        <span className="session-project-context"><span className="session-project-name" title={path || t("未提供项目路径")}>{name}</span>{!compact && path && path !== name ? <span className="session-project-path">{path}</span> : null}</span>
        <span className="session-project-count"><span className="count-badge">{countLabel}</span>{!compact && visible < total ? <small>{t("本页 {count} 个", { count: visible })}</small> : null}</span>
        <span className="session-project-chevron"><Icon name="chevron" /></span>
      </button>
      {actions}
    </h3>
    <div id={contentId} className="session-project-content" hidden={collapsed}>{collapsed ? null : children}</div>
  </section>;
}
