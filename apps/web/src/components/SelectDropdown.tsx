import { createPortal } from "react-dom";
import { useCallback, useEffect, useId, useLayoutEffect, useMemo, useRef, useState, type CSSProperties, type KeyboardEvent } from "react";
import { anchoredMenuStyle, matchesSearch, watchMenuAnchor } from "./anchoredMenu";
import { Icon } from "./ui";

export type SelectOption = {
  value: string;
  label: string;
  detail?: string;
  disabled?: boolean;
  title?: string;
};

export type SelectGroup = {
  label?: string;
  options: SelectOption[];
};

/**
 * ADR0552: viewport-bounded dropdown picker for mobile and remote views. Replaces native `<select>`
 * popups that expand past narrow phone screens when options carry long paths or model names.
 */
export function SelectDropdown({
  label,
  value,
  options,
  groups,
  placeholder = "",
  disabled = false,
  className = "",
  minMenuWidth = 0,
  maxMenuHeight = 260,
  search,
  onChange,
}: {
  label: string;
  value: string;
  options?: SelectOption[];
  groups?: SelectGroup[];
  placeholder?: string;
  disabled?: boolean;
  className?: string;
  minMenuWidth?: number;
  maxMenuHeight?: number;
  /** Adds a search box above the options, matching their label and detail. */
  search?: { label: string; placeholder: string; empty: string };
  onChange: (value: string) => void;
}) {
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  const [menuStyle, setMenuStyle] = useState<CSSProperties>({});
  const trigger = useRef<HTMLButtonElement>(null);
  const menu = useRef<HTMLDivElement>(null);
  const searchInput = useRef<HTMLInputElement>(null);
  const focusEdge = useRef<"selected" | "first" | "last">("selected");
  const listboxId = useId();

  const normalizedGroups = useMemo<SelectGroup[]>(() => {
    if (groups && groups.length > 0) return groups.filter((group) => group.options.length > 0);
    if (options && options.length > 0) return [{ options }];
    return [];
  }, [groups, options]);

  const flatOptions = useMemo(
    () => normalizedGroups.flatMap((group) => group.options),
    [normalizedGroups],
  );
  const selectedOption = flatOptions.find((option) => option.value === value) ?? null;

  const visibleGroups = useMemo(
    () => query.trim()
      ? normalizedGroups
        .map((group) => ({ ...group, options: group.options.filter((option) => matchesSearch(query, option.label, option.detail)) }))
        .filter((group) => group.options.length > 0)
      : normalizedGroups,
    [normalizedGroups, query],
  );

  const closeAndFocusTrigger = useCallback(() => {
    setOpen(false);
    trigger.current?.focus();
  }, []);

  const enabledButtons = () =>
    Array.from(menu.current?.querySelectorAll<HTMLButtonElement>('button[role="option"]:not(:disabled)') ?? []);

  const positionMenu = useCallback(() => {
    if (!trigger.current) return;
    const style = anchoredMenuStyle(trigger.current.getBoundingClientRect(), { minWidth: minMenuWidth, maxHeight: maxMenuHeight });
    if (style) setMenuStyle(style);
    else setOpen(false);
  }, [maxMenuHeight, minMenuWidth]);

  useEffect(() => {
    if (disabled) setOpen(false);
  }, [disabled]);

  useLayoutEffect(() => {
    if (!open) { setQuery(""); return; }
    positionMenu();
  }, [open, positionMenu, normalizedGroups]);

  useEffect(() => {
    if (!open) return;
    const choices = enabledButtons();
    if (choices.length > 0) {
      const target = focusEdge.current === "first"
        ? choices[0]
        : focusEdge.current === "last"
          ? choices[choices.length - 1]
          : choices.find((node) => node.getAttribute("aria-selected") === "true") ?? choices[0];
      target?.focus();
      target?.scrollIntoView?.({ block: "nearest" });
    }
    const outside = (event: PointerEvent) => {
      if (
        event.target instanceof Node &&
        !trigger.current?.contains(event.target) &&
        !menu.current?.contains(event.target)
      ) {
        setOpen(false);
      }
    };
    const onEscape = (event: globalThis.KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        closeAndFocusTrigger();
      }
    };
    document.addEventListener("pointerdown", outside);
    document.addEventListener("keydown", onEscape, true);
    const unwatch = watchMenuAnchor(positionMenu, () => menu.current);
    return () => {
      document.removeEventListener("pointerdown", outside);
      document.removeEventListener("keydown", onEscape, true);
      unwatch();
    };
  }, [open, closeAndFocusTrigger, positionMenu]);

  const onTriggerKeyDown = (event: KeyboardEvent<HTMLButtonElement>) => {
    if (disabled) return;
    if (event.key === "ArrowDown") {
      event.preventDefault();
      focusEdge.current = "selected";
      setOpen(true);
    } else if (event.key === "ArrowUp") {
      event.preventDefault();
      focusEdge.current = "last";
      setOpen(true);
    } else if (event.key === "Escape" && open) {
      event.preventDefault();
      event.stopPropagation();
      setOpen(false);
    }
  };

  const onMenuKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    if (event.nativeEvent.isComposing || event.keyCode === 229) return;
    if (event.key === "Tab") {
      setOpen(false);
      return;
    }
    const searching = event.target === searchInput.current;
    if (searching && event.key === "Enter") {
      event.preventDefault();
      if (query.trim()) enabledButtons()[0]?.click();
      return;
    }
    // Home/End keep moving the caret while typing.
    if (searching && ["Home", "End"].includes(event.key)) return;
    if (!["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key)) return;
    event.preventDefault();
    const choices = enabledButtons();
    if (!choices.length) return;
    const current = choices.indexOf(document.activeElement as HTMLButtonElement);
    if (event.key === "ArrowUp" && current === 0 && searchInput.current) {
      searchInput.current.focus();
      return;
    }
    const next = event.key === "Home"
      ? 0
      : event.key === "End"
        ? choices.length - 1
        : current < 0
          ? event.key === "ArrowUp" ? choices.length - 1 : 0
          : (current + (event.key === "ArrowUp" ? -1 : 1) + choices.length) % choices.length;
    choices[next]?.focus();
    choices[next]?.scrollIntoView?.({ block: "nearest" });
  };

  const displayText = selectedOption?.label ?? placeholder;
  const isPlaceholder = !selectedOption && !!placeholder;
  const triggerTitle = selectedOption?.title ?? (selectedOption?.detail ? `${selectedOption.label} · ${selectedOption.detail}` : selectedOption?.label) ?? undefined;
  const portalTarget = typeof document !== "undefined" ? trigger.current?.closest("dialog") ?? document.body : null;

  return (
    <div className={`select-dropdown ${className}`.trim()}>
      <button
        ref={trigger}
        type="button"
        role="combobox"
        className={`select-dropdown-trigger${isPlaceholder ? " is-placeholder" : ""}`}
        aria-label={label}
        aria-haspopup="listbox"
        aria-expanded={open}
        aria-controls={open ? listboxId : undefined}
        data-value={value}
        title={triggerTitle}
        disabled={disabled}
        onClick={() => {
          if (disabled) return;
          focusEdge.current = "selected";
          setOpen((previous) => !previous);
        }}
        onKeyDown={onTriggerKeyDown}
      >
        <span className="select-dropdown-value">{displayText}</span>
        <Icon name="chevron" />
      </button>
      {open && !disabled && portalTarget
        ? createPortal(
            <div
              ref={menu}
              tabIndex={-1}
              className="select-dropdown-menu"
              style={menuStyle}
              onKeyDown={onMenuKeyDown}
            >
              {search ? <label className="search menu-search">
                <Icon name="search" />
                <input ref={searchInput} type="search" maxLength={256} autoComplete="off" autoCapitalize="none" spellCheck={false} aria-label={search.label} placeholder={search.placeholder} value={query} onChange={(event) => setQuery(event.target.value)} />
              </label> : null}
              {search && query.trim() && !visibleGroups.length ? <p className="select-dropdown-empty" role="status">{search.empty}</p> : null}
              <div id={listboxId} role="listbox" aria-label={label} className="select-dropdown-list">
              {visibleGroups.map((group, groupIndex) => {
                const content = group.options.map((option) => {
                  const selected = option.value === value;
                  return (
                    <button
                      key={`${groupIndex}:${option.value}`}
                      type="button"
                      role="option"
                      tabIndex={-1}
                      aria-selected={selected}
                      aria-disabled={option.disabled || undefined}
                      disabled={option.disabled}
                      data-value={option.value}
                      title={option.title ?? (option.detail ? `${option.label} · ${option.detail}` : option.label)}
                      className={`select-dropdown-option${option.detail ? " has-detail" : ""}`}
                      onClick={() => {
                        if (option.disabled) return;
                        onChange(option.value);
                        closeAndFocusTrigger();
                      }}
                    >
                      <span className="select-dropdown-option-text">
                        <span className="select-dropdown-option-label">{option.label}</span>
                        {option.detail ? <span className="select-dropdown-option-detail">{option.detail}</span> : null}
                      </span>
                      {selected ? <Icon name="check" /> : null}
                    </button>
                  );
                });
                if (group.label) {
                  return (
                    <div key={group.label} role="group" aria-label={group.label} className="select-dropdown-group">
                      <div className="select-dropdown-group-label" aria-hidden="true">{group.label}</div>
                      {content}
                    </div>
                  );
                }
                return <div key={`group-${groupIndex}`} role="none" className="select-dropdown-group">{content}</div>;
              })}
              </div>
            </div>,
            portalTarget,
          )
        : null}
    </div>
  );
}
