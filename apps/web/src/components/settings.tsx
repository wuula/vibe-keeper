import { useId, useRef, useState, type ReactNode } from "react";
import { Icon, Modal, type IconName } from "./ui";
import { translate as t } from "../i18n";
import { HelpTooltip } from "./HelpTooltip";

export function HelpButton({ title, children }: { title: string; children: ReactNode }) {
  const [open, setOpen] = useState(false);
  const trigger = useRef<HTMLButtonElement>(null);
  return <>
    <button ref={trigger} type="button" className="help-button" aria-label={t("{title}说明", { title })} title={t("{title}说明", { title })} onClick={() => setOpen(true)}>?</button>
    {open ? <Modal title={t("{title}说明", { title })} dismissOnEscape returnFocus={trigger} onClose={() => setOpen(false)} className="help-modal"><div className="help-text">{children}</div></Modal> : null}
  </>;
}

export function SettingsSection({ title, help, icon, summary, collapsible = true, defaultOpen = false, open: controlledOpen, onOpenChange, headerExtra, regionLabel, role, className = "", children }: {
  title: string;
  help?: ReactNode;
  icon?: IconName;
  summary?: string;
  collapsible?: boolean;
  defaultOpen?: boolean;
  open?: boolean;
  onOpenChange?: (open: boolean) => void;
  headerExtra?: ReactNode;
  regionLabel?: string;
  role?: "region" | "group";
  className?: string;
  children: ReactNode;
}) {
  const [internalOpen, setInternalOpen] = useState(defaultOpen);
  const bodyId = useId();
  const open = controlledOpen ?? internalOpen;
  const expanded = !collapsible || open;
  const change = (next: boolean) => { setInternalOpen(next); onOpenChange?.(next); };
  return <section className={`settings-section ${className}`} role={role} aria-label={regionLabel} data-settings-section={title}>
    <div className="settings-heading" data-collapsible={collapsible}>
      {icon && <span className="settings-section-icon"><Icon name={icon} /></span>}
      <div className="settings-heading-main">
        <div className="settings-title-row">
        <h3 className="settings-title">{collapsible
          ? <button type="button" className="settings-toggle" aria-label={title} aria-expanded={expanded} aria-controls={bodyId} onClick={() => change(!open)}>{title}<Icon name="chevron" /></button>
          : title}</h3>
        {help ? <HelpButton title={title}>{help}</HelpButton> : null}
        </div>
        {summary && <p className="settings-summary" title={summary}>{summary}</p>}
      </div>
      {headerExtra ? <div className="settings-tools">{headerExtra}</div> : null}
    </div>
    <div className="settings-body" id={bodyId} hidden={!expanded}>{children}</div>
  </section>;
}

/**
 * Global settings layout (ADR0366, ADR0502): every category page uses the same three levels — a
 * group heading, cards of divided rows, and rows with the title on the left and one control area
 * on the right. Explanations stay out of sight behind an ⓘ next to the title (`hint`); only live
 * state (`status`: on/off, unsaved, unsupported…) shows as a line under the title. Extra content
 * of a row (fields, actions, notices) goes in `SettingsDetail`.
 */
export function SettingsGroup({ title, help, description, label, className = "", children }: {
  title: string; help?: ReactNode; description?: ReactNode; label?: string; className?: string; children: ReactNode;
}) {
  return <section className={`settings-group ${className}`} aria-label={label}>
    <div className="settings-group-heading"><h3>{title}</h3>{help ?? (description ? <SettingsHint title={title}>{description}</SettingsHint> : null)}</div>
    {children}
  </section>;
}

/** The ⓘ beside a title; hover, focus or tap shows the explanation. */
export function SettingsHint({ title, children }: { title: string; children: ReactNode }) {
  return <HelpTooltip variant="info" label={t("{title}说明", { title })}>{children}</HelpTooltip>;
}

export function SettingsCard({ label, role, className = "", children }: { label?: string; role?: "group" | "region"; className?: string; children: ReactNode }) {
  return <div className={`settings-card ${className}`} role={role} aria-label={label}>{children}</div>;
}

/** A switch row is a `<label>` so clicking its text toggles the switch, as before. */
export function SettingsRow({ title, hint, status, control, as = "div", className = "" }: {
  title: ReactNode; hint?: ReactNode; status?: ReactNode; control?: ReactNode; as?: "div" | "label"; className?: string;
}) {
  const Tag = as;
  return <Tag className={`settings-row ${className}`}>
    <span className="settings-row-text">
      <span className="settings-row-title"><strong>{title}</strong>{hint ? <SettingsHint title={typeof title === "string" ? title : t("此项")}>{hint}</SettingsHint> : null}</span>
      {status ? <small>{status}</small> : null}
    </span>
    {control ? <span className="settings-row-control">{control}</span> : null}
  </Tag>;
}

export function SettingsDetail({ children, className = "" }: { children: ReactNode; className?: string }) {
  return <div className={`settings-detail ${className}`}>{children}</div>;
}
