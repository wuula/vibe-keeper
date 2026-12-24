import { useEffect, useMemo, useState } from "react";
import { SettingsCard, SettingsDetail, SettingsGroup, SettingsHint, SettingsRow } from "../../components/settings";
import { Notice } from "../../components/ui";
import { translate as t } from "../../i18n";
import type { Platform } from "../../lib/model";
import {
  BUILTIN_SHORTCUTS,
  SHORTCUT_DEFS,
  SHORTCUT_GROUPS,
  chordFromEvent,
  defaultShortcut,
  findShortcutConflicts,
  formatShortcut,
  getShortcut,
  isShortcutCustomized,
  replaceShortcutOverride,
  resetAllShortcuts,
  setRecordingShortcut,
  setShortcutOverride,
  useShortcutOverrides,
  validateShortcutChord,
  type ShortcutDefinition,
  type ShortcutId,
} from "../shortcuts/shortcuts";

type PendingConflict = {
  id: ShortcutId;
  chord: string;
  conflicts: ShortcutDefinition[];
};

/**
 * ADR0459: Keyboard Shortcuts tab inside Global Settings. Lets users search, record, clear,
 * resolve scope conflicts, and reset any or all workbench/editor/terminal shortcuts.
 */
export function ShortcutSettings({ platform }: { platform: Platform }) {
  const overrides = useShortcutOverrides();
  const [query, setQuery] = useState("");
  const [recordingId, setRecordingId] = useState<ShortcutId | null>(null);
  const [error, setError] = useState<{ id: ShortcutId; message: string } | null>(null);
  const [conflict, setConflict] = useState<PendingConflict | null>(null);

  const customizedCount = useMemo(
    () => SHORTCUT_DEFS.filter(def => isShortcutCustomized(def.id, platform, overrides)).length,
    [platform, overrides],
  );

  useEffect(() => {
    setRecordingShortcut(recordingId !== null);
    return () => setRecordingShortcut(false);
  }, [recordingId]);

  useEffect(() => {
    if (!recordingId) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.isComposing) return;
      if (event.key === "Escape" && !event.ctrlKey && !event.metaKey && !event.altKey && !event.shiftKey) {
        event.preventDefault();
        event.stopPropagation();
        setRecordingId(null);
        setError(null);
        return;
      }
      if ((event.key === "Backspace" || event.key === "Delete") && !event.ctrlKey && !event.metaKey && !event.altKey && !event.shiftKey) {
        event.preventDefault();
        event.stopPropagation();
        setShortcutOverride(recordingId, "", platform);
        setRecordingId(null);
        setError(null);
        setConflict(null);
        return;
      }
      const chord = chordFromEvent(event);
      if (!chord) return;
      event.preventDefault();
      event.stopPropagation();
      const validation = validateShortcutChord(chord, platform);
      if (!validation.ok) {
        setError({
          id: recordingId,
          message: validation.reason === "reserved"
            ? t("该组合键由系统或标签切换保留，请换一个按键。")
            : t("请包含 ⌘ / Ctrl / Alt 修饰键，或使用功能键 F1–F12。"),
        });
        return;
      }
      const conflicts = findShortcutConflicts(recordingId, validation.chord, platform, overrides);
      if (conflicts.length) {
        setRecordingId(null);
        setError(null);
        setConflict({ id: recordingId, chord: validation.chord, conflicts });
        return;
      }
      setShortcutOverride(recordingId, validation.chord, platform);
      setRecordingId(null);
      setError(null);
      setConflict(null);
    };
    const onPointerDown = (event: PointerEvent) => {
      const target = event.target as HTMLElement | null;
      if (target?.closest(`[data-shortcut-id="${recordingId}"] .shortcut-key-button`)) return;
      setRecordingId(null);
      setError(null);
    };
    window.addEventListener("keydown", onKeyDown, true);
    window.addEventListener("pointerdown", onPointerDown, true);
    return () => {
      window.removeEventListener("keydown", onKeyDown, true);
      window.removeEventListener("pointerdown", onPointerDown, true);
    };
  }, [recordingId, platform, overrides]);

  const normalizedQuery = query.trim().toLowerCase();
  const visibleGroups = useMemo(() => SHORTCUT_GROUPS.map(group => {
    const items = SHORTCUT_DEFS.filter(def => {
      if (def.group !== group.id) return false;
      if (!normalizedQuery) return true;
      const label = def.label().toLowerCase();
      const activeKey = formatShortcut(getShortcut(def.id, platform, overrides), platform).toLowerCase();
      const rawKey = getShortcut(def.id, platform, overrides).toLowerCase();
      return label.includes(normalizedQuery) || activeKey.includes(normalizedQuery) || rawKey.includes(normalizedQuery);
    });
    return { ...group, items };
  }).filter(group => group.items.length > 0), [normalizedQuery, platform, overrides]);

  const visibleBuiltins = useMemo(() => BUILTIN_SHORTCUTS.filter(item => {
    if (!normalizedQuery) return true;
    const label = item.label().toLowerCase();
    const keys = item.keys(platform).toLowerCase();
    return label.includes(normalizedQuery) || keys.includes(normalizedQuery);
  }), [normalizedQuery, platform]);

  const startRecording = (id: ShortcutId) => {
    setError(null);
    setConflict(null);
    setRecordingId(current => current === id ? null : id);
  };

  return <div className="shortcut-settings">
    <div className="shortcut-settings-toolbar">
      <input
        type="search"
        className="shortcut-settings-search"
        aria-label={t("搜索快捷键")}
        placeholder={t("搜索快捷键名称或按键…")}
        value={query}
        onChange={event => setQuery(event.target.value)}
        onKeyDown={event => {
          if (event.key === "Escape" && query) {
            event.preventDefault();
            event.stopPropagation();
            setQuery("");
          }
        }}
      />
      <button
        type="button"
        className="button subtle"
        disabled={customizedCount === 0}
        onClick={() => { resetAllShortcuts(); setRecordingId(null); setError(null); setConflict(null); }}
      >
        {t("恢复全部默认")}
      </button>
      <SettingsHint title={t("快捷键")}>{t("点击按键后直接按下新的组合键；按 Esc 取消录制，按 Backspace 清空。内置终端中单 Ctrl 组合仍保留给 Shell。")}</SettingsHint>
    </div>
    {visibleGroups.length === 0 && visibleBuiltins.length === 0 ? (
      <p className="field-hint">{t("没有匹配的快捷键。")}</p>
    ) : <>
      {visibleGroups.map(group => (
        <SettingsGroup key={group.id} title={group.label()}>
          <SettingsCard>
            {group.items.map(def => {
              const activeChord = getShortcut(def.id, platform, overrides);
              const display = formatShortcut(activeChord, platform);
              const defaultDisplay = formatShortcut(defaultShortcut(def.id, platform), platform);
              const customized = isShortcutCustomized(def.id, platform, overrides);
              const isRecording = recordingId === def.id;
              const rowError = error?.id === def.id ? error.message : null;
              const rowConflict = conflict?.id === def.id ? conflict : null;
              return <div key={def.id} className="settings-item shortcut-row-item" data-shortcut-id={def.id}>
                <SettingsRow
                  title={<span className="shortcut-row-title"><span>{def.label()}</span>{customized ? <span className="shortcut-badge">{t("已修改")}</span> : null}</span>}
                  status={customized ? t("默认：{key}", { key: defaultDisplay }) : undefined}
                  control={<div className="shortcut-row-actions">
                    <button
                      type="button"
                      className={`shortcut-key-button${isRecording ? " is-recording" : ""}${!display ? " is-empty" : ""}`}
                      aria-label={isRecording ? t("正在录制「{name}」快捷键", { name: def.label() }) : t("修改「{name}」快捷键", { name: def.label() })}
                      aria-pressed={isRecording}
                      onClick={() => startRecording(def.id)}
                    >
                      {isRecording ? <span className="shortcut-recording-label">{t("请按下快捷键…")}</span>
                        : display ? <kbd>{display}</kbd>
                        : <span className="shortcut-unbound">{t("未设置")}</span>}
                    </button>
                    {activeChord && !isRecording ? (
                      <button
                        type="button"
                        className="text-button shortcut-action-link"
                        aria-label={t("清空「{name}」快捷键", { name: def.label() })}
                        onClick={() => { setShortcutOverride(def.id, "", platform); setError(null); setConflict(null); }}
                      >
                        {t("清空")}
                      </button>
                    ) : null}
                    {customized ? (
                      <button
                        type="button"
                        className="text-button shortcut-action-link"
                        aria-label={t("恢复「{name}」默认快捷键", { name: def.label() })}
                        onClick={() => { setShortcutOverride(def.id, null, platform); setRecordingId(null); setError(null); setConflict(null); }}
                      >
                        {t("恢复默认")}
                      </button>
                    ) : null}
                  </div>}
                />
                {rowError ? <SettingsDetail><Notice tone="warning">{rowError}</Notice></SettingsDetail> : null}
                {rowConflict ? <SettingsDetail>
                  <Notice tone="warning">
                    <div className="shortcut-conflict-bar">
                      <span>{t("按键 {key} 与「{names}」冲突。", {
                        key: formatShortcut(rowConflict.chord, platform),
                        names: rowConflict.conflicts.map(item => item.label()).join("、"),
                      })}</span>
                      <div className="shortcut-conflict-actions">
                        <button type="button" className="button subtle" onClick={() => {
                          replaceShortcutOverride(rowConflict.id, rowConflict.chord, rowConflict.conflicts.map(item => item.id), platform);
                          setConflict(null);
                        }}>
                          {t("替换并清空冲突项")}
                        </button>
                        <button type="button" className="button subtle" onClick={() => setConflict(null)}>{t("取消")}</button>
                      </div>
                    </div>
                  </Notice>
                </SettingsDetail> : null}
              </div>;
            })}
          </SettingsCard>
        </SettingsGroup>
      ))}
      {visibleBuiltins.length > 0 ? (
        <SettingsGroup title={t("内置快捷键（只读参考）")}>
          <SettingsCard>
            {visibleBuiltins.map(item => (
              <div key={item.id} className="settings-item shortcut-row-item">
                <SettingsRow
                  title={item.label()}
                  control={<span className="shortcut-readonly-keys">
                    {item.keys(platform).split(" / ").map((part, index) => <span key={part}>{index ? " / " : null}<kbd>{part}</kbd></span>)}
                  </span>}
                />
              </div>
            ))}
          </SettingsCard>
        </SettingsGroup>
      ) : null}
    </>}
  </div>;
}
