import { useEffect, useRef, type KeyboardEvent } from "react";
import { Icon, type IconName } from "../../components/ui";
import { translate as t } from "../../i18n";
import { shortcutLabel, shortcutPlatform, useShortcutOverrides, type ShortcutId } from "../shortcuts/shortcuts";

export type LeftView = "files" | "search" | "git";

const VIEWS: { view: LeftView; icon: IconName; label: () => string; shortcut: ShortcutId }[] = [
  { view: "files", icon: "folder", label: () => t("工作空间"), shortcut: "showFiles" },
  { view: "search", icon: "search", label: () => t("搜索"), shortcut: "searchFiles" },
  { view: "git", icon: "branch", label: () => "Git", shortcut: "showGit" },
];

/** Each view renders its own tab row, so a keyboard switch hands focus to the next row's tab. */
let pendingFocus: LeftView | null = null;

/** ADR0474/ADR0475: the left pane's views as icon-only tabs in a row of their own above the
 *  view (IDEA/VSCode-style switching without a second vertical bar); the view's own title and
 *  actions sit on the row below. ←/→ move between tabs. */
/** `current` is null while the pane is closed: no tab is selected and any tab opens the pane. */
export function LeftViewTabs({ current, onSelect }: { current: LeftView | null; onSelect: (view: LeftView) => void }) {
  useShortcutOverrides();
  const platform = shortcutPlatform();
  const list = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!current || pendingFocus !== current) return;
    pendingFocus = null;
    list.current?.querySelector<HTMLButtonElement>(`[data-view="${current}"]`)?.focus();
  }, [current]);
  const keyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    const step = event.key === "ArrowRight" ? 1 : event.key === "ArrowLeft" ? -1 : 0;
    if (!step) return;
    event.preventDefault();
    const index = (VIEWS.findIndex(item => item.view === current) + step + VIEWS.length) % VIEWS.length;
    pendingFocus = VIEWS[index].view;
    onSelect(VIEWS[index].view);
  };
  return <div ref={list} className="left-view-tabs" role="tablist" aria-label={t("左侧视图")} onKeyDown={keyDown}>
    {VIEWS.map(({ view, icon, label, shortcut }) => {
      const key = shortcutLabel(shortcut, platform);
      const selected = view === current;
      return <button key={view} type="button" role="tab" data-view={view} className="left-view-tab" aria-selected={selected} tabIndex={selected || (!current && view === "files") ? 0 : -1}
        aria-label={label()} title={key ? `${label()}（${key}）` : label()} onClick={() => onSelect(view)}>
        <Icon name={icon} />
      </button>;
    })}
  </div>;
}
