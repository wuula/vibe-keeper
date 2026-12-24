import { createContext, useCallback, useContext, useEffect, useRef, useState, type ReactNode } from "react";
import { checkReleaseUpdate, isTauri, loadReleaseUpdateInfo, openReleasePage, type ReleaseUpdateInfo, type ReleaseUpdateResult } from "../../lib/bridge";
import { Notice } from "../../components/ui";
import { SettingsCard, SettingsDetail, SettingsGroup, SettingsRow } from "../../components/settings";
import { translate as t } from "../../i18n";
import { defaultReleasePreferences, parseReleasePreferences, RELEASE_CHECK_KEY, releaseCheckDue, type ReleasePreferences } from "./releasePreferences";

type Controller = {
  info: ReleaseUpdateInfo | null; result: ReleaseUpdateResult | null; checking: boolean; error: string | null;
  preferences: ReleasePreferences; storageFailed: boolean; opening: boolean; openFailed: boolean;
  check: () => Promise<void>; configure: (enabled: boolean) => void; ignore: () => void; open: (tag?: string) => Promise<void>;
};
const Context = createContext<Controller | null>(null);

function errorMessage(code: string): string {
  if (code === "rate_limited") return t("GitHub 请求受限，请稍后重试或前往发布页。");
  if (code === "not_configured") return t("更新地址尚未配置。");
  if (code === "invalid_response") return t("更新信息无法识别，请稍后重试或前往发布页。");
  return t("检查更新失败，请检查网络后重试或前往发布页。");
}

export function ReleaseUpdatesProvider({ children }: { children: ReactNode }) {
  const [info, setInfo] = useState<ReleaseUpdateInfo | null>(null);
  const [preferences, setPreferences] = useState<ReleasePreferences>(() => {
    try { return parseReleasePreferences(typeof window === "undefined" ? null : localStorage.getItem(RELEASE_CHECK_KEY)); }
    catch { return { ...defaultReleasePreferences }; }
  });
  const stored = useRef(preferences);
  const [storageFailed, setStorageFailed] = useState(false);
  const [result, setResult] = useState<ReleaseUpdateResult | null>(null);
  const [checking, setChecking] = useState(false);
  const pending = useRef(false);
  const [error, setError] = useState<string | null>(null);
  const [opening, setOpening] = useState(false);
  const openingRef = useRef(false);
  const [openFailed, setOpenFailed] = useState(false);

  useEffect(() => {
    if (!isTauri) return;
    let active = true;
    void loadReleaseUpdateInfo().then(value => { if (active) setInfo(value); })
      .catch(() => { if (active) setError("info"); });
    return () => { active = false; };
  }, []);

  const save = useCallback((next: ReleasePreferences): boolean => {
    try { localStorage.setItem(RELEASE_CHECK_KEY, JSON.stringify(next)); }
    catch { setStorageFailed(true); return false; }
    stored.current = next; setPreferences(next); setStorageFailed(false); return true;
  }, []);

  const check = useCallback(async (manual = true) => {
    if (!info?.repository || pending.current) return;
    const settings = stored.current;
    if (!manual && (!info.automaticChecks || !releaseCheckDue(settings, Date.now()))) return;
    const saved = save({ ...settings, lastAttemptMs: Date.now() });
    // Automatic checks require a durable timestamp, including failed attempts.
    if (!saved && !manual) return;
    pending.current = true; setChecking(true); setError(null);
    try { setResult(await checkReleaseUpdate()); }
    catch (failure) { setError(String(failure)); }
    finally { pending.current = false; setChecking(false); }
  }, [info, save]);

  useEffect(() => {
    if (!info?.repository || !info.automaticChecks || !preferences.autoCheck) return;
    let started = false;
    const run = () => { if (started && document.visibilityState === "visible") void check(false); };
    const timer = window.setTimeout(() => { started = true; run(); }, 10_000);
    const interval = window.setInterval(run, 60_000);
    document.addEventListener("visibilitychange", run);
    return () => { clearTimeout(timer); clearInterval(interval); document.removeEventListener("visibilitychange", run); };
  }, [info, preferences.autoCheck, check]);

  const open = async (tag?: string) => {
    if (openingRef.current) return;
    openingRef.current = true; setOpening(true); setOpenFailed(false);
    try { await openReleasePage(tag); }
    catch { setOpenFailed(true); }
    finally { openingRef.current = false; setOpening(false); }
  };
  const value: Controller = { info, preferences, storageFailed, result, checking, error, opening, openFailed,
    check: () => check(), configure: enabled => { save({ ...stored.current, autoCheck: enabled }); },
    ignore: () => { if (result?.release) save({ ...stored.current, ignoredVersion: result.release.version }); }, open };
  return <Context.Provider value={value}>{children}</Context.Provider>;
}

export function ReleaseUpdateNotice() {
  const state = useContext(Context);
  const release = state?.result?.release;
  if (!state || !release || release.version === state.preferences.ignoredVersion) return null;
  return <Notice>
    <strong>{t("发现新版本 {version}", { version: release.version })}</strong>
    <div className="button-row">
      <button className="button subtle" disabled={state.opening} onClick={() => void state.open(release.tag)}>{t("前往 GitHub 下载")}</button>
      <button className="text-button" onClick={state.ignore}>{t("忽略此版本")}</button>
    </div>
    {state.openFailed ? <p>{t("无法打开浏览器，请稍后重试。")}</p> : null}
    {state.storageFailed ? <p>{t("无法保存更新偏好，请检查本地存储后重试。")}</p> : null}
  </Notice>;
}

export function ReleaseUpdateSettings() {
  const state = useContext(Context);
  if (!state || !isTauri) return null;
  const { info, result, checking, preferences } = state;
  const release = result?.release;
  return <SettingsGroup className="release-update-settings" title={t("版本与更新")}>
    <SettingsCard>
      <section className="settings-item">
        <SettingsRow title={info ? t("当前版本 {version}", { version: info.currentVersion }) : t("正在读取版本信息…")} control={<>
          <button type="button" className="button subtle" disabled={!info?.repository || checking} aria-busy={checking} onClick={() => void state.check()}>{checking ? t("正在检查更新…") : t("检查更新")}</button>
          <button type="button" className="button subtle" disabled={!info?.repository || state.opening} onClick={() => void state.open(release?.tag)}>{t("前往 GitHub 下载")}</button>
        </>} />
        {(info && !info.repository) || state.error || state.storageFailed || state.openFailed || (!checking && !state.error && (result?.status === "up_to_date" || result?.status === "no_release")) || release ? <SettingsDetail>
          {info && !info.repository ? <Notice tone="warning">{t("更新地址尚未配置。")}</Notice> : null}
          {state.error ? <Notice tone="warning">{errorMessage(state.error)}</Notice> : null}
          {state.storageFailed ? <Notice tone="warning">{t("无法保存更新偏好，请检查本地存储后重试。")}</Notice> : null}
          {state.openFailed ? <Notice tone="warning">{t("无法打开浏览器，请稍后重试。")}</Notice> : null}
          {!checking && !state.error && result?.status === "up_to_date" ? <p role="status" className="field-hint">{t("当前已是最新版本。")}</p> : null}
          {!checking && !state.error && result?.status === "no_release" ? <p role="status" className="field-hint">{t("尚无适用于当前平台的公开安装包。")}</p> : null}
          {release ? <>
            <p role="status"><strong>{t("发现新版本 {version}", { version: release.version })}</strong></p>
            {release.notes ? <p className="release-notes">{release.notes}</p> : null}
            {preferences.ignoredVersion === release.version ? <p className="field-hint">{t("已忽略此版本的自动提示，仍可手动下载。")}</p> : <div className="settings-actions"><button type="button" className="text-button" onClick={state.ignore}>{t("忽略此版本")}</button></div>}
          </> : null}
        </SettingsDetail> : null}
      </section>
      <section className="settings-item">
        <SettingsRow as="label" title={t("自动检查新版本")} hint={t("每天最多后台检查一次，发现新版后由你前往 GitHub 下载并安装。")} status={info?.repository && !info.automaticChecks ? t("开发版仅支持手动检查。") : undefined}
          control={<button type="button" role="switch" aria-label={t("自动检查新版本")} aria-checked={preferences.autoCheck} className={`switch ${preferences.autoCheck ? "on" : ""}`} disabled={!info?.repository || !info.automaticChecks} onClick={() => state.configure(!preferences.autoCheck)}><span /></button>} />
      </section>
    </SettingsCard>
  </SettingsGroup>;
}
