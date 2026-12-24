import type { ReactNode } from "react";
import { Icon, type IconName } from "../../components/ui";
import { translate as t } from "../../i18n";
import { CatalogMenu } from "../sessions/CatalogMenu";

/**
 * ADR0463: shared editor-toolbar pieces. Frequent actions are icon buttons whose pressed state is
 * filled; the rest live in one "More actions" menu so a toolbar never shows a row of text buttons.
 */
export function ToolbarIcon({ icon, label, shortcut, title: hint, pressed, disabled, className = "", onClick }: { icon: IconName; label: string; shortcut?: string | null; title?: string; pressed?: boolean; disabled?: boolean; className?: string; onClick: () => void }) {
  const title = hint ?? (shortcut ? `${label}（${shortcut}）` : label);
  return <button type="button" className={`icon-button toolbar-icon ${className}`.trim()} aria-label={label} title={title} aria-pressed={pressed} disabled={disabled} onClick={onClick}><Icon name={icon} /></button>;
}

/** A group of mutually exclusive icon choices (e.g. Markdown source/split/preview). */
export function ToolbarChoice<T extends string>({ label, value, options, onChange }: { label: string; value: T; options: { value: T; icon: IconName; label: string }[]; onChange: (value: T) => void }) {
  return <div className="toolbar-choice" role="group" aria-label={label}>
    {options.map(option => <button key={option.value} type="button" className="icon-button toolbar-icon" aria-label={option.label} title={option.label} aria-pressed={value === option.value} onClick={() => { if (value !== option.value) onChange(option.value); }}><Icon name={option.icon} /></button>)}
  </div>;
}

export function ToolbarMenu({ label = t("更多操作"), children }: { label?: string; children: ReactNode }) {
  return <CatalogMenu label={label} className="toolbar-menu">{children}</CatalogMenu>;
}

/** One menu row; a toggle (`pressed` set) shows a check mark while on. */
export function ToolbarMenuItem({ icon, label, shortcut, pressed, disabled, title, danger, onClick }: { icon: IconName; label: string; shortcut?: string | null; pressed?: boolean; disabled?: boolean; title?: string; danger?: boolean; onClick: () => void }) {
  return <button type="button" className={danger ? "danger" : undefined} aria-pressed={pressed} disabled={disabled} title={title} onClick={onClick}>
    <Icon name={icon} /><span className="toolbar-menu-label">{label}</span>
    {shortcut ? <kbd className="toolbar-menu-key">{shortcut}</kbd> : null}
    {pressed !== undefined ? <span className="toolbar-menu-check" aria-hidden="true">{pressed ? <Icon name="check" /> : null}</span> : null}
  </button>;
}
