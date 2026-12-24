import { ReleaseUpdateSettings } from "../updates/ReleaseUpdates";
import { useRef, useState, type KeyboardEvent } from "react";
import { LanguageSettings } from "./Preferences";
import { NotificationSettings } from "./NotificationSettings";
import { MessageChannelSettings } from "./MessageChannelSettings";
import { TerminalIntegrationSettings } from "./TerminalIntegrationSettings";
import { ShortcutSettings } from "./ShortcutSettings";
import { EditorDisplaySettings, WorkbenchDisplaySettings } from "./EditorDisplaySettings";
import type { AppSnapshot, WorkspacePreferences } from "../../lib/model";
import type { Mutate } from "../../app/workspace";
import { translate as t } from "../../i18n";
import { SettingsCard, SettingsGroup } from "../../components/settings";
import { Icon, type IconName } from "../../components/ui";

type CategoryId = "general" | "editor" | "agents" | "shortcuts" | "notifications" | "about";

/**
 * ADR0502: a standard settings window — categories in a sidebar on the left, one category page
 * on the right that scrolls on its own. The sidebar is an ARIA vertical tablist.
 */
export function GlobalSettings({ preferences, platform, mutate, busy }: {
  preferences?: WorkspacePreferences | null; platform: AppSnapshot["platform"]; mutate: Mutate; busy: boolean;
}) {
  const [category, setCategory] = useState<CategoryId>("general");
  const list = useRef<HTMLDivElement>(null);
  const categories: { id: CategoryId; label: string; icon: IconName }[] = [
    { id: "general", label: t("通用"), icon: "gear" },
    { id: "editor", label: t("编辑器"), icon: "code" },
    { id: "agents", label: t("AI 工具"), icon: "sparkle" },
    { id: "shortcuts", label: t("快捷键"), icon: "keyboard" },
    { id: "notifications", label: t("消息通知"), icon: "bell" },
    { id: "about", label: t("关于"), icon: "info" },
  ];
  const current = categories.find(item => item.id === category) ?? categories[0];
  const move = (event: KeyboardEvent) => {
    const index = categories.findIndex(item => item.id === current.id);
    const next = event.key === "ArrowDown" || event.key === "ArrowRight" ? index + 1
      : event.key === "ArrowUp" || event.key === "ArrowLeft" ? index - 1
      : event.key === "Home" ? 0 : event.key === "End" ? categories.length - 1 : null;
    if (next === null) return;
    event.preventDefault();
    const target = categories[(next + categories.length) % categories.length];
    setCategory(target.id);
    list.current?.querySelector<HTMLElement>(`#settings-tab-${target.id}`)?.focus();
  };
  const panel = (id: CategoryId) => ({
    className: "settings-panel", role: "tabpanel", id: `settings-panel-${id}`, "aria-labelledby": `settings-tab-${id}`, hidden: current.id !== id,
  } as const);
  return <div className="settings-window">
    <div ref={list} className="settings-nav" role="tablist" aria-orientation="vertical" aria-label={t("全局设置分类")} onKeyDown={move}>
      {categories.map(item => <button key={item.id} type="button" role="tab" id={`settings-tab-${item.id}`} tabIndex={current.id === item.id ? 0 : -1}
        aria-selected={current.id === item.id} aria-controls={`settings-panel-${item.id}`} className={`settings-tab ${current.id === item.id ? "active" : ""}`}
        onClick={() => setCategory(item.id)}><Icon name={item.icon} /><span>{item.label}</span></button>)}
    </div>
    <div className="settings-content">
      <h2 className="settings-page-title">{current.label}</h2>
      <div {...panel("general")}>
        <SettingsGroup title={t("界面")}>
          <SettingsCard>
            <LanguageSettings preferences={preferences} mutate={mutate} busy={busy} />
            <WorkbenchDisplaySettings />
          </SettingsCard>
        </SettingsGroup>
      </div>
      <div {...panel("editor")}>
        <EditorDisplaySettings />
      </div>
      <div {...panel("agents")}>
        <TerminalIntegrationSettings busy={busy} windowControl={{ preferences, platform, mutate }} />
      </div>
      <div {...panel("shortcuts")}>
        {current.id === "shortcuts" ? <ShortcutSettings platform={platform} /> : null}
      </div>
      <div {...panel("notifications")}>
        <NotificationSettings preferences={preferences} platform={platform} mutate={mutate} busy={busy} />
        <MessageChannelSettings preferences={preferences} mutate={mutate} busy={busy} />
      </div>
      <div {...panel("about")}>
        <ReleaseUpdateSettings />
      </div>
    </div>
  </div>;
}
