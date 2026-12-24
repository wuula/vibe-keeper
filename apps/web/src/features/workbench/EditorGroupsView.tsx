import { useRef, useState, type DragEvent } from "react";
import { Icon } from "../../components/ui";
import { translate as t } from "../../i18n";
import { PopupMenu, type PopupMenuItem } from "../workspace/ProjectFiles";
import { Splitter } from "./Splitter";
import { EDITOR_GROUP_MIN_RATIO, canSplit, resizeGroups, type EditorGroups } from "./editorGroups";
import { keysToRight } from "./tabHistory";
import { BlankAreaPopup, useBlankAreaMenu } from "./blankAreaMenu";
import type { WorkbenchTab } from "./SessionWorkbench";

const TAB_DRAG = "application/x-vibe-workbench-tab";

export type EditorGroupActions = {
  onSelectTab: (key: string) => void;
  onCloseTab: (key: string) => void;
  onCloseOthers: (key: string) => void;
  /** ADR0452: close the tabs right of this one, or the group's tabs without unsaved edits. */
  onCloseToRight?: (key: string) => void;
  onCloseSaved?: (key: string) => void;
  canCloseSaved?: (key: string) => boolean;
  onFocusGroup: (id: string) => void;
  onMoveTab: (key: string, groupId: string, index?: number) => void;
  onSplitTab: (key: string) => void;
  onResizeGroups: (ratios: number[]) => void;
  /** ADR0439: a click on the empty part of a tab strip opens a new scratch text in that group. */
  onNewScratch?: (groupId: string) => void;
  /** ADR0439/ADR0443: "save as" for tabs that hold text (scratch texts and text files). */
  onSaveAs?: (key: string) => void;
  canSaveAs?: (key: string) => boolean;
  /** ADR0450: paths a tab can copy (file: full and relative; scratch text: full only). */
  pathOf?: (key: string) => { full: string; relative?: string } | null;
  onCopyText?: (text: string) => void;
  /** ADR0535: file tabs show their file in Finder / File Explorer. */
  onReveal?: (key: string) => void;
  canReveal?: (key: string) => boolean;
  /** ADR0461 (M12-T11): pin protection and opening a second view of the same file side by side. */
  onTogglePin?: (key: string) => void;
  onCloneSplit?: (key: string) => void;
  canCloneSplit?: (key: string) => boolean;
  onCompareClipboard?: (key: string) => void;
  /** ADR0534: the empty part of a tab strip reopens a closed tab or closes the group's tabs. */
  onReopenTab?: () => void;
  canReopenTab?: () => boolean;
  onCloseGroup?: (groupId: string) => void;
  canCloseGroup?: (groupId: string) => boolean;
  /** ADR0540: the empty editor area above the terminal also offers quick open. */
  onQuickOpen?: () => void;
};

/**
 * ADR0540 (M11-T121): with no tabs open, the top area above a shown terminal stays as an empty
 * editor area. Its right-click (or Shift+F10 after a click) offers the everyday ways to fill it.
 */
export function EmptyEditorArea({ groups, actions }: { groups: EditorGroups; actions: EditorGroupActions }) {
  const blank = useBlankAreaMenu();
  const items = (): PopupMenuItem[] => [
    ...(actions.onNewScratch ? [{ label: t("新建临时文本"), onSelect: () => actions.onNewScratch!(groups.focused) }] : []),
    ...(actions.onReopenTab ? [{ label: t("重新打开关闭的标签"), disabled: !actions.canReopenTab?.(), onSelect: actions.onReopenTab }] : []),
    ...(actions.onQuickOpen ? [{ label: t("快速打开文件…"), onSelect: actions.onQuickOpen }] : []),
  ];
  return <div className="workbench-editor-empty" tabIndex={-1} {...blank.handlers}>
    <p className="workbench-editor-empty-hint">{t("从工作空间打开文件，或右键新建临时文本")}</p>
    <BlankAreaPopup label={t("编辑区菜单")} menu={blank} items={items} />
  </div>;
}

/**
 * ADR0433: VS Code-like editor groups in the top area. Groups sit side by side with draggable
 * dividers; tabs drag within and between groups, and "split right" moves a tab into a new group.
 * Only the active tab of each group is mounted.
 */
export function EditorGroupsView({ tabs, groups, actions }: { tabs: WorkbenchTab[]; groups: EditorGroups; actions: EditorGroupActions }) {
  const byKey = new Map(tabs.map(tab => [tab.key, tab]));
  const area = useRef<HTMLDivElement>(null);
  const origin = useRef<number[]>(groups.ratios);
  const [menu, setMenu] = useState<{ key: string; left: number; top: number; trigger: HTMLElement } | null>(null);
  const [dropTarget, setDropTarget] = useState<string | null>(null);
  const multiple = groups.groups.length > 1;
  const blank = useBlankAreaMenu("[data-tab-key]");
  const blankItems = (): PopupMenuItem[] => {
    const groupId = blank.anchor?.trigger.closest<HTMLElement>("[data-group-id]")?.dataset.groupId;
    if (!groupId) return [];
    return [
      ...(actions.onNewScratch ? [{ label: t("新建临时文本"), onSelect: () => actions.onNewScratch!(groupId) }] : []),
      ...(actions.onReopenTab ? [{ label: t("重新打开关闭的标签"), disabled: !actions.canReopenTab?.(), onSelect: actions.onReopenTab }] : []),
      ...(actions.onCloseGroup ? ["separator" as const, { label: t("关闭此组全部标签"), disabled: !actions.canCloseGroup?.(groupId), onSelect: () => actions.onCloseGroup!(groupId) }] : []),
    ];
  };

  const dropIndex = (event: DragEvent, keys: string[]) => {
    const tab = (event.target as HTMLElement).closest<HTMLElement>("[data-tab-key]");
    if (!tab) return keys.length;
    const index = keys.indexOf(tab.dataset.tabKey!);
    const box = tab.getBoundingClientRect();
    return index < 0 ? keys.length : index + (event.clientX > box.left + box.width / 2 ? 1 : 0);
  };
  const accepts = (event: DragEvent) => event.dataTransfer.types.includes(TAB_DRAG);

  const menuItems = (key: string): PopupMenuItem[] => {
    const index = groups.groups.findIndex(group => group.keys.includes(key));
    const left = groups.groups[index - 1], right = groups.groups[index + 1];
    const items: PopupMenuItem[] = [];
    if (actions.onSaveAs && actions.canSaveAs?.(key)) items.push({ label: t("另存为…"), onSelect: () => actions.onSaveAs!(key) }, "separator");
    const paths = actions.onCopyText ? actions.pathOf?.(key) : null;
    if (paths) {
      items.push({ label: t("复制路径"), onSelect: () => { setMenu(null); actions.onCopyText!(paths.full); } });
      if (paths.relative) items.push({ label: t("复制相对路径"), onSelect: () => { setMenu(null); actions.onCopyText!(paths.relative!); } });
    }
    if (actions.onReveal && actions.canReveal?.(key)) items.push({ label: t("在系统文件管理器中显示"), onSelect: () => { setMenu(null); actions.onReveal!(key); } });
    if (items.length && items.at(-1) !== "separator") items.push("separator");
    items.push({ label: t("拆分到右侧"), disabled: !canSplit(groups, key), onSelect: () => actions.onSplitTab(key) });
    if (actions.onCloneSplit && actions.canCloneSplit?.(key)) items.push({ label: t("在右侧对照打开同一文件"), onSelect: () => { setMenu(null); actions.onCloneSplit!(key); } });
    if (actions.onCompareClipboard && actions.canCloneSplit?.(key)) items.push({ label: t("与剪贴板比较"), onSelect: () => { setMenu(null); actions.onCompareClipboard!(key); } });
    if (actions.onTogglePin) {
      const pinned = byKey.get(key)?.pinned === true;
      items.push({ label: pinned ? t("取消固定标签") : t("固定标签"), onSelect: () => { setMenu(null); actions.onTogglePin!(key); } });
    }
    if (left) items.push({ label: t("移到左侧编辑组"), onSelect: () => actions.onMoveTab(key, left.id) });
    if (right) items.push({ label: t("移到右侧编辑组"), onSelect: () => actions.onMoveTab(key, right.id) });
    items.push("separator", { label: t("关闭"), onSelect: () => actions.onCloseTab(key) }, { label: t("关闭其他标签"), disabled: (groups.groups[index]?.keys.length ?? 0) < 2, onSelect: () => actions.onCloseOthers(key) });
    if (actions.onCloseToRight) items.push({ label: t("关闭右侧标签"), disabled: !keysToRight(groups, key).length, onSelect: () => actions.onCloseToRight!(key) });
    if (actions.onCloseSaved) items.push({ label: t("关闭已保存的标签"), disabled: !actions.canCloseSaved?.(key), onSelect: () => actions.onCloseSaved!(key) });
    return items;
  };

  return <div ref={area} className="workbench-editor-groups">
    {groups.groups.map((group, groupIndex) => {
      const active = group.active ? byKey.get(group.active) : undefined;
      const focused = multiple && group.id === groups.focused;
      return [
        groupIndex > 0 ? <Splitter key={`split-${group.id}`} orientation="vertical" className="workbench-group-splitter" label={t("调整编辑组宽度")}
          value={Math.round(groups.ratios.slice(0, groupIndex).reduce((sum, ratio) => sum + ratio, 0) * 100)} min={EDITOR_GROUP_MIN_RATIO * 100} max={100 - EDITOR_GROUP_MIN_RATIO * 100}
          onDragStart={() => { origin.current = groups.ratios; }}
          onChange={delta => actions.onResizeGroups(resizeGroups(origin.current, groupIndex - 1, delta / Math.max(1, area.current?.clientWidth ?? 1)))}
          onStep={direction => actions.onResizeGroups(resizeGroups(groups.ratios, groupIndex - 1, direction * 0.05))}
          onCommit={() => undefined} /> : null,
        <section key={group.id} className={`workbench-group${focused ? " focused" : ""}${dropTarget === group.id ? " drop-target" : ""}`} style={{ flex: `${groups.ratios[groupIndex] ?? 1} 1 0` }}
          aria-label={multiple ? t("编辑组 {index}", { index: groupIndex + 1 }) : undefined} data-group-id={group.id}
          onPointerDownCapture={() => actions.onFocusGroup(group.id)} onFocusCapture={() => actions.onFocusGroup(group.id)}
          onDragOver={event => { if (!accepts(event)) return; event.preventDefault(); event.dataTransfer.dropEffect = "move"; setDropTarget(group.id); }}
          onDragLeave={event => { if (!event.currentTarget.contains(event.relatedTarget as Node | null)) setDropTarget(current => current === group.id ? null : current); }}
          onDrop={event => {
            const key = event.dataTransfer.getData(TAB_DRAG);
            setDropTarget(null);
            if (!key || !byKey.has(key)) return;
            event.preventDefault();
            // Dropping on the strip places the tab at the pointer; dropping on the content appends it.
            const onStrip = !!(event.target as HTMLElement).closest(".workbench-tab-strip");
            actions.onMoveTab(key, group.id, onStrip ? dropIndex(event, group.keys.filter(row => row !== key)) : undefined);
          }}>
          <div className="workbench-tab-strip-row" tabIndex={-1} {...blank.handlers} title={actions.onNewScratch ? t("单击标签右侧空白处新建临时文本") : undefined}
            onClick={event => { if (actions.onNewScratch && !(event.target as HTMLElement).closest("[data-tab-key], button")) actions.onNewScratch(group.id); }}>
            <div className="workbench-tab-strip" role="tablist" aria-label={multiple ? t("编辑组 {index} 的标签", { index: groupIndex + 1 }) : t("已打开的标签")}>
              {group.keys.map(key => {
                const tab = byKey.get(key);
                if (!tab) return null;
                const selected = key === group.active;
                return <div key={key} data-tab-key={key} className={`workbench-tab${selected ? " active" : ""}${tab.pinned ? " pinned" : ""}`} draggable
                  onDragStart={event => { event.dataTransfer.setData(TAB_DRAG, key); event.dataTransfer.effectAllowed = "move"; }}
                  onContextMenu={event => { event.preventDefault(); setMenu({ key, left: event.clientX, top: event.clientY, trigger: event.currentTarget.querySelector<HTMLElement>("[role=tab]") ?? event.currentTarget }); }}>
                  <button type="button" role="tab" aria-selected={selected} title={tab.tooltip ?? tab.title} onClick={() => actions.onSelectTab(key)}
                    onKeyDown={event => { if ((event.key === "F10" && event.shiftKey) || event.key === "ContextMenu") { event.preventDefault(); const box = event.currentTarget.getBoundingClientRect(); setMenu({ key, left: box.left, top: box.bottom, trigger: event.currentTarget }); } }}>
                    {tab.pinned ? <span className="workbench-tab-pin" aria-label={t("已固定")} title={t("已固定")}><Icon name="pin" /></span> : null}
                    {tab.icon ? <Icon name={tab.icon} /> : null}<span>{tab.title}</span>{tab.dirty ? <i className="workbench-tab-dirty" aria-label={t("未保存")} title={t("未保存")}>●</i> : null}
                  </button>
                  {tab.pinned && actions.onTogglePin
                    ? <button type="button" className="workbench-tab-close" aria-label={t("取消固定「{name}」", { name: tab.title })} title={t("取消固定标签")} onClick={() => actions.onTogglePin!(key)}>⚲</button>
                    : <button type="button" className="workbench-tab-close" aria-label={t("关闭标签「{name}」", { name: tab.title })} title={t("关闭标签")} onClick={() => actions.onCloseTab(key)}><Icon name="close" /></button>}
                </div>;
              })}
            </div>
            {/* ADR0479: no split button; tabs split from their menu ("拆分到右侧") or ⌘\\ / Ctrl+\\. */}
          </div>
          {/* Keyed by tab so switching tabs never reuses another tab's viewer state. */}
          {active ? <div key={active.key} role="tabpanel" className="workbench-tab-panel">{active.content}</div> : null}
        </section>,
      ];
    })}
    <BlankAreaPopup label={t("标签栏菜单")} menu={blank} items={blankItems} />
    {menu ? <PopupMenu label={t("标签操作：{name}", { name: byKey.get(menu.key)?.title ?? "" })} anchor={menu} items={menuItems(menu.key)} onClose={restore => { const trigger = menu.trigger; setMenu(null); if (restore) trigger.focus({ preventScroll: true }); }} /> : null}
  </div>;
}
