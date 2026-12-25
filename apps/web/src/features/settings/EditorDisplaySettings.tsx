import { useSyncExternalStore } from "react";
import { SettingsCard, SettingsGroup, SettingsRow } from "../../components/settings";
import { translate as t } from "../../i18n";
import {
  EDITOR_FONT_SIZE_RANGE,
  SIDEBAR_FONT_SIZE_RANGE,
  editorPreferences,
  resetEditorPreferences,
  setEditorPreferences,
  subscribeEditorPreferences,
  type AutoSaveMode,
} from "../workbench/editorPreferences";

/** ADR0460 (M12-T03/T06), ADR0502, ADR0505: editor settings (stored in localStorage), grouped by purpose. */
export function EditorDisplaySettings() {
  const prefs = useSyncExternalStore(subscribeEditorPreferences, editorPreferences, editorPreferences);
  return <>
    <SettingsGroup title={t("文件保存")}>
      <SettingsCard>
        <section className="settings-item" aria-label={t("自动保存")}>
          <SettingsRow as="label" title={t("自动保存")} hint={t("修改后自动保存到磁盘；若文件已被外部或 AI 修改，仍会提示冲突而不静默覆盖。")}
            control={<select aria-label={t("自动保存")} value={prefs.autoSave} onChange={event => setEditorPreferences({ autoSave: event.target.value as AutoSaveMode })}>
              <option value="off">{t("关闭（手动保存）")}</option>
              <option value="afterDelay">{t("输入停顿 1 秒后自动保存")}</option>
              <option value="onFocusChange">{t("失去焦点时自动保存")}</option>
            </select>} />
        </section>
        <section className="settings-item" aria-label={t("保存时自动格式化")}>
          <SettingsRow as="label" title={t("保存时自动格式化")} hint={t("手动保存时调用项目或本机已安装的格式化器（Prettier / rustfmt / ruff / gofmt）。")}
            control={<button type="button" role="switch" aria-label={t("保存时自动格式化")} aria-checked={prefs.formatOnSave} className={`switch ${prefs.formatOnSave ? "on" : ""}`} onClick={() => setEditorPreferences({ formatOnSave: !prefs.formatOnSave })}><span /></button>} />
        </section>
      </SettingsCard>
    </SettingsGroup>
    <SettingsGroup title={t("代码显示")}>
      <SettingsCard>
        <section className="settings-item" aria-label={t("编辑器字号")}>
          <SettingsRow title={t("编辑器字号")} hint={t("所有内置打开的文本即时生效（11–20px），也可在文件上方用 A−/A+ 调整。")}
            control={<span className="editor-pref-stepper">
              <button type="button" className="icon-button" aria-label={t("减小编辑器字号")} disabled={prefs.fontSize <= EDITOR_FONT_SIZE_RANGE.min} onClick={() => setEditorPreferences({ fontSize: prefs.fontSize - 0.5 })}>−</button>
              <output aria-label={t("当前编辑器字号")}>{prefs.fontSize}px</output>
              <button type="button" className="icon-button" aria-label={t("增大编辑器字号")} disabled={prefs.fontSize >= EDITOR_FONT_SIZE_RANGE.max} onClick={() => setEditorPreferences({ fontSize: prefs.fontSize + 0.5 })}>+</button>
            </span>} />
        </section>
      </SettingsCard>
    </SettingsGroup>
    <SettingsGroup title={t("重置")}>
      <SettingsCard>
        <section className="settings-item">
          <SettingsRow title={t("恢复编辑器默认设置")} hint={t("重置本页的自动保存、保存时自动格式化与编辑器字号；不影响自动换行和“通用”页的侧边栏字号。")}
            control={<button type="button" className="button subtle" onClick={() => resetEditorPreferences()}>{t("恢复默认")}</button>} />
        </section>
      </SettingsCard>
    </SettingsGroup>
  </>;
}

/** ADR0502, ADR0505: sidebar font size, shown under 通用 → 界面 as a plain row of that card. */
export function WorkbenchDisplaySettings() {
  const prefs = useSyncExternalStore(subscribeEditorPreferences, editorPreferences, editorPreferences);
  return <section className="settings-item" aria-label={t("侧边栏字号")}>
    <SettingsRow title={t("侧边栏字号")} hint={t("独立调整文件树、搜索结果与 Git 侧栏字号（11–16px）。")}
      control={<span className="editor-pref-stepper">
        <button type="button" className="icon-button" aria-label={t("减小侧边栏字号")} disabled={prefs.sidebarFontSize <= SIDEBAR_FONT_SIZE_RANGE.min} onClick={() => setEditorPreferences({ sidebarFontSize: prefs.sidebarFontSize - 0.5 })}>−</button>
        <output aria-label={t("当前侧边栏字号")}>{prefs.sidebarFontSize}px</output>
        <button type="button" className="icon-button" aria-label={t("增大侧边栏字号")} disabled={prefs.sidebarFontSize >= SIDEBAR_FONT_SIZE_RANGE.max} onClick={() => setEditorPreferences({ sidebarFontSize: prefs.sidebarFontSize + 0.5 })}>+</button>
      </span>} />
  </section>;
}
