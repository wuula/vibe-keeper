import { useEffect, useRef, useState } from "react";
import { isTauri, loadNotificationPermission, openNotificationSettings, saveErrorNotifications, saveSystemNotifications, sendTestNotification, type NotificationPermission } from "../../lib/bridge";
import { systemErrorNotificationsEnabled, type AppSnapshot, type WorkspacePreferences } from "../../lib/model";
import type { Mutate } from "../../app/workspace";
import { Modal, Notice } from "../../components/ui";
import { SettingsCard, SettingsDetail, SettingsGroup, SettingsRow } from "../../components/settings";
import { translate as t } from "../../i18n";

const permissionMessages: Record<NotificationPermission["state"], string> = {
  not_determined: t("尚未授予通知权限。请点击“申请通知权限”，在系统提示中允许 Vibe Keeper。"),
  denied: t("系统已拒绝 Vibe Keeper 通知，请在系统设置中打开“允许通知”。"),
  authorized: t("系统已允许 Vibe Keeper 发送通知。"),
  provisional: t("系统仅允许静默通知，请在系统设置中开启通知横幅。"),
  unknown: t("无法识别当前系统授权状态，请到系统设置核对。"),
  unbundled: t("当前运行方式没有独立的应用通知身份，请打开安装后的 Vibe Keeper.app 再开启通知。"),
  system_settings: t("请在 Windows 系统设置中核对应用通知权限。"),
};

/** Permission states under which the system may show the fixed test notification. */
const TESTABLE: NotificationPermission["state"][] = ["authorized", "provisional", "system_settings"];

export function NotificationSettings({ preferences, platform, mutate, busy }: {
  preferences?: WorkspacePreferences | null; platform: AppSnapshot["platform"]; mutate: Mutate; busy: boolean;
}) {
  const [failed, setFailed] = useState(false);
  const [errorFailed, setErrorFailed] = useState(false);
  const [guide, setGuide] = useState(false);
  const [opening, setOpening] = useState(false);
  const [openFailed, setOpenFailed] = useState(false);
  const [permission, setPermission] = useState<NotificationPermission | null>(null);
  const [checking, setChecking] = useState<"read" | "request" | null>(null);
  const [permissionFailed, setPermissionFailed] = useState(false);
  const [testResult, setTestResult] = useState<"pending" | "submitted" | "failed" | "blocked" | null>(null);
  const [testPending, setTestPending] = useState(false);
  const saving = useRef(false);
  const errorSaving = useRef(false);
  const generation = useRef(0);
  const settingsGeneration = useRef(0);
  const testing = useRef(false);
  useEffect(() => () => { generation.current++; settingsGeneration.current++; }, []);
  const enabled = preferences?.system_notifications_enabled ?? false;
  const supported = typeof preferences?.system_notifications_enabled === "boolean";
  const errorSupported = typeof preferences?.system_error_notifications_enabled === "boolean";
  const errorEnabled = systemErrorNotificationsEnabled(preferences);

  /** Resolves to the confirmed permission, or null when the read failed or a newer read replaced it. */
  const checkPermission = async (request: boolean): Promise<NotificationPermission | null> => {
    const current = ++generation.current;
    setChecking(request ? "request" : "read");
    setPermission(null); setPermissionFailed(false); setTestResult(null);
    try {
      const result = await loadNotificationPermission(request);
      if (current !== generation.current) return null;
      setPermission(result);
      return result;
    } catch {
      if (current === generation.current) setPermissionFailed(true);
      return null;
    } finally {
      if (current === generation.current) setChecking(null);
    }
  };
  const showGuide = (request: boolean) => {
    settingsGeneration.current++;
    setOpenFailed(false); setOpening(false); setGuide(true);
    void checkPermission(request);
  };
  const closeGuide = () => {
    generation.current++;
    settingsGeneration.current++;
    setGuide(false); setChecking(null); setTestResult(null);
  };
  const configure = async () => {
    if (!preferences || !supported || saving.current || busy) return;
    saving.current = true;
    setFailed(false);
    try {
      const next = !enabled;
      const ok = await mutate(() => saveSystemNotifications({ ...preferences, system_notifications_enabled: next }),
        next ? t("系统通知开关已保存，正在检查系统权限。") : t("系统通知已关闭。"), { updatePreferences: true, deferRefresh: true, refresh: "base" });
      setFailed(!ok);
      // Permission requests follow a confirmed user opt-in, never a mount/effect.
      if (ok && next) showGuide(platform === "macos");
    } finally { saving.current = false; }
  };
  const configureErrors = async () => {
    if (!preferences || !enabled || !errorSupported || errorSaving.current || busy) return;
    errorSaving.current = true;
    setErrorFailed(false);
    try {
      const next = !errorEnabled;
      const ok = await mutate(
        () => saveErrorNotifications({ ...preferences, system_error_notifications_enabled: next }),
        next ? t("系统错误通知已开启。") : t("系统错误通知已关闭。"),
        { updatePreferences: true, deferRefresh: true, refresh: "base" },
      );
      setErrorFailed(!ok);
    } finally { errorSaving.current = false; }
  };
  const openSettings = async () => {
    if (opening) return;
    const current = ++settingsGeneration.current;
    setOpening(true); setOpenFailed(false);
    try { await openNotificationSettings(); }
    catch { if (current === settingsGeneration.current) setOpenFailed(true); }
    finally { if (current === settingsGeneration.current) setOpening(false); }
  };
  // ADR0510: one button re-reads the permission (never requests it) and sends the fixed test
  // notification only when the system allows notifications; otherwise it reports nothing was sent.
  const testNotification = async () => {
    if (checking || testing.current) return;
    testing.current = true; setTestPending(true);
    try {
      const result = await checkPermission(false);
      if (!result) return;
      const current = generation.current;
      if (!enabled || !TESTABLE.includes(result.state)) { setTestResult("blocked"); return; }
      setTestResult("pending");
      try {
        await sendTestNotification();
        if (current === generation.current) setTestResult("submitted");
      } catch {
        if (current === generation.current) setTestResult("failed");
      }
    } finally { testing.current = false; setTestPending(false); }
  };
  return <SettingsGroup title={t("本机通知")} description={t("完成、失败或守护暂停时弹出系统通知，预览含项目路径和回复片段。")}>
    <SettingsCard role="region" label={t("系统通知设置")} className="notification-settings">
      <section className="settings-item">
        <SettingsRow as="label" title={t("系统通知")} status={!supported ? t("当前版本不支持") : enabled ? t("已开启") : t("未开启")}
          control={<button role="switch" aria-label={t("系统通知")} aria-checked={enabled} className={`switch ${enabled ? "on" : ""}`} disabled={!supported || !isTauri || busy} onClick={() => void configure()}><span /></button>} />
        {!supported || failed || enabled ? <SettingsDetail>
          {!supported ? <Notice tone="warning">{t("当前版本不支持通知设置，请更新桌面和本机服务。")}</Notice> : null}
          {failed ? <Notice tone="danger">{t("通知设置未确认，请刷新状态后再操作。")}</Notice> : null}
          {enabled ? <div className="settings-actions"><button className="button subtle" onClick={() => showGuide(false)}>{t("系统权限说明")}</button></div> : null}
        </SettingsDetail> : null}
      </section>
      <section className="settings-item">
        <SettingsRow as="label" className="notification-error-toggle" title={t("错误通知")} hint={t("回复失败时通过系统通知发送提示；不影响完成、守护暂停或应用内错误记录。")}
          control={<button role="switch" aria-label={t("系统错误通知")} aria-checked={errorEnabled} className={`switch ${errorEnabled ? "on" : ""}`} disabled={!enabled || !errorSupported || !isTauri || busy} onClick={() => void configureErrors()}><span /></button>} />
        {!errorSupported || errorFailed ? <SettingsDetail>
          {!errorSupported ? <Notice tone="warning">{t("当前版本不支持逐通道错误通知，请更新桌面和本机服务。")}</Notice> : null}
          {errorFailed ? <Notice tone="danger">{t("系统错误通知设置未确认，请刷新状态后再操作。")}</Notice> : null}
        </SettingsDetail> : null}
      </section>
    </SettingsCard>
    {guide ? <Modal title={t("允许系统通知")} onClose={closeGuide}>
      {checking ? <p role="status">{checking === "request" ? t("正在请求系统通知权限…请处理系统弹出的授权提示。") : t("正在检查系统通知权限…")}</p> : null}
      {permissionFailed ? <Notice tone="warning">{t("无法确认系统通知权限，请重新检查。应用开关仍已保存。")}</Notice> : null}
      {permission ? <p role="status">{permissionMessages[permission.state]}</p> : null}
      {permission?.state === "authorized" && permission.alerts_enabled === false ? <Notice tone="warning">{t("系统通知横幅尚未开启，请在系统设置中选择“横幅”或“提醒”。")}</Notice> : null}
      {permission?.state !== "unbundled" ? <p>{platform === "windows" ? t("Windows：设置 → 系统 → 通知（Windows 10 为“通知和操作”），开启通知总开关和应用通知。") : t("Mac：系统设置 → 通知 → Vibe Keeper → 允许通知。")}</p> : null}
      {permission?.state !== "unbundled" && platform === "macos" ? <p>{t("想让通知停留更久：在同一页把提醒样式改为“持续”（旧版 macOS 为“提醒”），通知会一直显示到你处理。")}</p> : null}
      {openFailed ? <Notice tone="warning">{t("无法打开系统通知设置，请按上面的路径手动打开。")}</Notice> : null}
      {testResult === "submitted" ? <Notice>{t("测试通知已提交，请查看系统通知。未出现横幅时请检查专注模式和横幅设置。")}</Notice> : null}
      {testResult === "failed" ? <Notice tone="warning">{t("测试通知未获确认，请检查系统权限后重试。")}</Notice> : null}
      {testResult === "blocked" ? <Notice tone="warning">{t("系统尚未允许通知，未发送测试通知。")}</Notice> : null}
      <div className="modal-actions">
        <button className="button subtle" disabled={!isTauri || opening} onClick={() => void openSettings()}>{opening ? t("正在打开…") : t("打开系统通知设置")}</button>
        {permission?.state === "not_determined"
          ? <button className="button primary" disabled={!enabled || Boolean(checking)} onClick={() => void checkPermission(true)}>{t("申请通知权限")}</button>
          : <button className="button primary" disabled={!isTauri || Boolean(checking) || testPending} onClick={() => void testNotification()}>
            {checking ? t("正在检查…") : testPending ? t("正在发送…") : t("测试通知")}</button>}
      </div>
    </Modal> : null}
  </SettingsGroup>;
}
