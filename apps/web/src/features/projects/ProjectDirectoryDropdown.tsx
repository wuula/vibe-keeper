import { createPortal } from "react-dom";
import { useCallback, useEffect, useId, useLayoutEffect, useRef, useState, type CSSProperties, type KeyboardEvent } from "react";
import { anchoredMenuStyle, matchesSearch, watchMenuAnchor } from "../../components/anchoredMenu";
import { Icon } from "../../components/ui";
import { translate as t } from "../../i18n";

const SEARCH = -1;
const LAST = Number.MAX_SAFE_INTEGER;

export function ProjectDirectoryDropdown({ directory, recentDirectories, disabled, onChooseNew, onSelect, onRemove }: { directory: string; recentDirectories: string[]; disabled: boolean; onChooseNew: () => void; onSelect: (directory: string) => void; onRemove: (directory: string) => void }) {
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  const [menuStyle, setMenuStyle] = useState<CSSProperties>({});
  const wrapper = useRef<HTMLDivElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const popover = useRef<HTMLDivElement>(null);
  const search = useRef<HTMLInputElement>(null);
  const focusIndex = useRef(SEARCH);
  const menuId = useId();
  const matches = recentDirectories.filter(path => matchesSearch(query, path));
  const items = () => Array.from(popover.current?.querySelectorAll<HTMLButtonElement>("button") ?? []);
  const inside = (node: EventTarget | null) => node instanceof Node && (!!wrapper.current?.contains(node) || !!popover.current?.contains(node));
  const show = (index: number) => { focusIndex.current = index; setQuery(""); setOpen(true); };
  const close = () => { setOpen(false); trigger.current?.focus(); };
  const choose = (path: string) => { onSelect(path); close(); };
  const position = useCallback(() => {
    if (!trigger.current) return;
    const style = anchoredMenuStyle(trigger.current.getBoundingClientRect(), { maxHeight: 360 });
    if (style) setMenuStyle(style); else setOpen(false);
  }, []);
  useEffect(() => {
    if (disabled) setOpen(false);
  }, [disabled]);
  // The menu lives in the dialog's top layer, outside the scrolling form that used to cut it off.
  useLayoutEffect(() => {
    if (!open) return;
    position();
    return watchMenuAnchor(position, () => popover.current);
  }, [open, position]);
  useEffect(() => {
    if (!open) return;
    if (!popover.current?.contains(document.activeElement)) {
      const choices = items();
      if (focusIndex.current === SEARCH && search.current) search.current.focus();
      else choices[Math.min(Math.max(focusIndex.current, 0), choices.length - 1)]?.focus();
    }
    const outside = (event: PointerEvent) => { if (!inside(event.target)) setOpen(false); };
    document.addEventListener("pointerdown", outside);
    return () => document.removeEventListener("pointerdown", outside);
  }, [open, recentDirectories]);
  const navigate = (event: KeyboardEvent) => {
    if (event.nativeEvent.isComposing || event.keyCode === 229) return;
    const searching = event.target === search.current;
    if (event.key === "Escape" && open) { event.preventDefault(); event.stopPropagation(); close(); }
    else if (event.key === "Tab" && open) close();
    else if (event.key === "Enter" && searching) {
      event.preventDefault();
      if (query.trim() && matches[0]) choose(matches[0]);
    } else if (["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key)) {
      // Home/End keep moving the caret while typing.
      if (disabled || ((!open || searching) && ["Home", "End"].includes(event.key))) return;
      event.preventDefault();
      if (!open) { show(event.key === "ArrowUp" ? LAST : SEARCH); return; }
      const stops: HTMLElement[] = [...(search.current ? [search.current] : []), ...items()];
      const buttons = items();
      const current = stops.indexOf(document.activeElement as HTMLElement);
      const next = event.key === "Home" ? buttons[0] : event.key === "End" ? buttons[buttons.length - 1] : stops[(current + (event.key === "ArrowUp" ? -1 : 1) + stops.length) % stops.length];
      next?.focus();
    }
  };
  return <div className="project-directory-dropdown" ref={wrapper} onKeyDown={navigate} onBlur={event => { if (event.relatedTarget && !inside(event.relatedTarget)) setOpen(false); }}>
    <span className="project-directory-label">{t("项目目录")}</span>
    <button ref={trigger} type="button" className="project-directory-trigger" aria-label={t("项目目录")} aria-haspopup="menu" aria-expanded={open} aria-controls={open ? menuId : undefined} title={directory || undefined} disabled={disabled} onClick={() => { if (open) setOpen(false); else show(SEARCH); }}><span>{directory || t("选择项目目录")}</span><Icon name="chevron" /></button>
    {open && !disabled ? createPortal(<div ref={popover} tabIndex={-1} className="project-directory-popover" style={menuStyle}>
      {recentDirectories.length ? <label className="search menu-search"><Icon name="search" /><input ref={search} type="search" maxLength={256} autoComplete="off" spellCheck={false} aria-label={t("搜索目录")} placeholder={t("搜索目录名称或路径")} value={query} onChange={event => setQuery(event.target.value)} /></label> : null}
      <div id={menuId} role="menu" aria-label={t("项目目录")} className="project-directory-menu">
        <button type="button" role="menuitem" tabIndex={-1} className="project-directory-new" onClick={() => { close(); onChooseNew(); }}><Icon name="folder" />{t("打开新目录…")}</button>
        {matches.length ? <><div role="separator" className="project-directory-separator" />{matches.map(path => <div key={path} role="none" className="project-directory-row">
          <button type="button" role="menuitemradio" aria-checked={directory === path} tabIndex={-1} title={path} className="project-directory-choice" onClick={() => choose(path)}><span>{path}</span>{directory === path ? <Icon name="check" /> : null}</button>
          <button type="button" role="menuitem" tabIndex={-1} className="project-directory-remove" aria-label={t("删除最近记录：{directory}", { directory: path })} title={t("删除最近记录")} onClick={event => { focusIndex.current = items().indexOf(event.currentTarget); onRemove(path); }}><Icon name="close" /></button>
        </div>)}</> : <p className="project-directory-empty" role="status">{recentDirectories.length ? t("没有匹配的目录") : t("暂无最近打开的目录")}</p>}
      </div>
    </div>, trigger.current?.closest("dialog") ?? document.body) : null}
  </div>;
}
