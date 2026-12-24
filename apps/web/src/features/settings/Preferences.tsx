import { useRef, useState } from "react";
import { isTauri, openAccessibilitySettings, saveWorkspacePreferences } from "../../lib/bridge";
import { LOCALE_PREFERENCES, translate as t, type LocalePreference } from "../../i18n";
import type { AppSnapshot, WorkspacePreferences } from "../../lib/model";
import { Notice } from "../../components/ui";
import { SettingsDetail, SettingsRow } from "../../components/settings";
import type { Mutate } from "../../app/workspace";


export function RenameForm({ id, name, kind, preferences, mutate, busy, onSaved }: {
  id: string; name: string; kind: "session_names" | "terminal_names"; preferences: WorkspacePreferences;
  mutate: Mutate; busy: boolean; onSaved: (preferences: WorkspacePreferences, name?: string) => void;
}) {
  const [value, setValue] = useState(name);
  const [failed, setFailed] = useState(false);
  const [pending, setPending] = useState<"save" | "reset" | null>(null);
  const saving = useRef(false);
  const input = useRef<HTMLInputElement>(null);
  const composing = useRef(false);
  const submitAfterComposition = useRef(false);
  const save = async (reset = false) => {
    if (saving.current || busy) return;
    const nextName = input.current?.value.trim() ?? value.trim();
    if (!reset && !nextName) {
      input.current?.reportValidity();
      input.current?.focus();
      return;
    }
    saving.current = true;
    setPending(reset ? "reset" : "save");
    setFailed(false);
    const names = { ...preferences[kind] };
    if (reset) delete names[id]; else names[id] = nextName;
    try {
      let saved: WorkspacePreferences | undefined;
      const ok = await mutate(async () => {
        saved = await saveWorkspacePreferences({ ...preferences, [kind]: names });
        return saved;
      }, reset ? t("已恢复原始名称。") : t("名称已保存。"), { deferRefresh: !reset, updatePreferences: true });
      if (ok && saved) onSaved(saved, reset ? undefined : nextName);
      else setFailed(true);
    } finally {
      saving.current = false;
      setPending(null);
    }
  };
  const requestSave = () => {
    if (composing.current) { submitAfterComposition.current = true; return; }
    void save();
  };
  return <form className="form-stack" onSubmit={(event) => { event.preventDefault(); requestSave(); }}>
    <p className="muted">{t("设置便于识别的名称，重开应用后仍会保留。")}</p>
    {failed ? <Notice tone="danger">{t("保存未确认，名称已保留。若其他窗口已修改设置，请关闭后重新打开再保存。")}</Notice> : null}
    <label>{t("显示名称")}<input ref={input} autoFocus value={value} onChange={(event) => setValue(event.target.value)} onCompositionStart={() => { composing.current = true; }} onCompositionEnd={(event) => { composing.current = false; setValue(event.currentTarget.value); if (submitAfterComposition.current) { submitAfterComposition.current = false; queueMicrotask(requestSave); } }} maxLength={128} required /></label>
    <div className="modal-actions"><button type="button" className="button subtle" disabled={busy || !!pending || !isTauri || !preferences[kind][id]} onClick={() => void save(true)}>{pending === "reset" ? t("正在恢复…") : t("恢复原始名称")}</button><button type="button" className="button primary" aria-busy={pending === "save"} disabled={busy || !!pending || !isTauri} onPointerUp={(event) => { if (event.isPrimary && event.button === 0) requestSave(); }} onClick={requestSave}>{pending === "save" ? t("正在保存…") : t("保存名称")}</button></div>
  </form>;
}

export function EnhancedWindowControlSettings({ preferences, platform, mutate, busy, className = "" }: { preferences?: WorkspacePreferences | null; platform: AppSnapshot["platform"]; mutate: Mutate; busy: boolean; className?: string }) {
  const [failed, setFailed] = useState(false);
  const [openFailed, setOpenFailed] = useState(false);
  const [opening, setOpening] = useState(false);
  const pending = useRef(false);
  const enabled = preferences?.enhanced_guard_enabled ?? false;
  const openSettings = async () => {
    setOpening(true);
    setOpenFailed(false);
    try { await openAccessibilitySettings(); }
    catch { setOpenFailed(true); }
    finally { setOpening(false); }
  };
  const configure = async (next: boolean) => {
    if (!preferences || pending.current || opening) return;
    pending.current = true;
    try {
      const ok = await mutate(
        () => saveWorkspacePreferences({ ...preferences, enhanced_guard_enabled: next }),
        next ? t("增强窗口控制已开启。") : t("增强窗口控制已关闭。"),
        { updatePreferences: true },
      );
      setFailed(!ok);
      if (ok) {
        setOpenFailed(false);
        if (next && platform === "macos") await openSettings();
      }
    } finally { pending.current = false; }
  };
  return <section className={`settings-item ${className}`} aria-label={t("增强窗口控制设置")}>
    <SettingsRow as="label" title={t("增强窗口控制")} hint={<div className="integration-scope">
      <p>{t("开启后，可从电脑或手机停止系统终端（Terminal/iTerm2）中正在回复的 Claude。")}</p>
      <p className="integration-note">{t("需要在“系统设置 → 隐私与安全性 → 辅助功能”中允许 Vibe Keeper；内置终端里的 Claude 不用开。")}</p>
    </div>}
      control={<button role="switch" aria-label={t("增强窗口控制")} aria-checked={enabled} className={`switch ${enabled ? "on" : ""}`} disabled={!preferences || !isTauri || busy || opening} onClick={() => void configure(!enabled)}><span /></button>} />
    {enabled && platform === "macos" ? <SettingsDetail>
      <div className="settings-actions"><button type="button" className="button subtle" disabled={!isTauri || busy || opening} onClick={() => void openSettings()}>{t("打开辅助功能设置")}</button></div>
      {openFailed ? <Notice tone="warning">{t("无法打开系统设置，请手动前往“系统设置 → 隐私与安全性 → 辅助功能”。增强窗口控制开关已保存。")}</Notice> : null}
    </SettingsDetail> : null}
    {failed ? <SettingsDetail><Notice tone="danger">{t("设置未确认，请刷新状态后再操作。")}</Notice></SettingsDetail> : null}
  </section>;
}

export function LanguageSettings({ preferences, mutate, busy }: { preferences?: WorkspacePreferences | null; mutate: Mutate; busy: boolean }) {
  const [failed, setFailed] = useState(false);
  const current = preferences?.locale ?? "auto";
  // Language names stay in their own language so the entry stays findable under any UI language.
  const label = (value: LocalePreference) => value === "auto" ? t("跟随系统") : value === "zh_cn" ? "简体中文" : "English";
  const choose = async (next: LocalePreference) => {
    if (!preferences || next === current) return;
    const ok = await mutate(() => saveWorkspacePreferences({ ...preferences, locale: next }), t("界面语言已切换。"), { updatePreferences: true });
    setFailed(!ok);
  };
  return <section className="settings-item" aria-label={t("界面语言")}>
    <SettingsRow as="label" title={t("界面语言")} hint={t("切换后立即生效，无需重启。手机页面始终跟随手机浏览器语言。")}
      control={<select aria-label={t("界面语言")} value={current} disabled={!preferences || !isTauri || busy} onChange={(event) => void choose(event.target.value as LocalePreference)}>
        {LOCALE_PREFERENCES.map((value) => <option key={value} value={value}>{label(value)}</option>)}
      </select>} />
    {failed ? <SettingsDetail><Notice tone="danger">{t("设置未确认，请刷新状态后再操作。")}</Notice></SettingsDetail> : null}
  </section>;
}

