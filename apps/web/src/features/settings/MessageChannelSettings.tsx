import { useEffect, useRef, useState } from "react";
import { isTauri, saveNotificationChannels, sendChannelTest } from "../../lib/bridge";
import {
  NOTIFICATION_CHANNEL_KINDS,
  channelDeliverable,
  notificationChannels,
  validChannelUrl,
  validChannelSecret,
  validChannelTarget,
  type NotificationChannelKind,
  type NotificationChannels,
  type WorkspacePreferences,
} from "../../lib/model";
import type { Mutate } from "../../app/workspace";
import { Icon, Notice } from "../../components/ui";
import { SettingsCard, SettingsDetail, SettingsGroup, SettingsRow } from "../../components/settings";
import { translate as t } from "../../i18n";


type Field = { label: string; placeholder: string; required: boolean };
type ChannelMeta = { label: string; url?: Field; secret?: Field; target?: Field; help: string; fixedUrl?: string };

/** ADR0385: each provider shows only the fields its official API needs. */
const channelMeta = (): Record<NotificationChannelKind, ChannelMeta> => ({
  dingtalk: {
    label: t("钉钉"),
    url: { label: t("{channel} Webhook 地址", { channel: t("钉钉") }), placeholder: "https://oapi.dingtalk.com/robot/send?access_token=...", required: true },
    secret: { label: t("加签密钥（可选）"), placeholder: "SEC...", required: false },
    help: t("在钉钉群“智能群助手”添加自定义机器人后复制 Webhook；选择“加签”安全设置时同时填写密钥。"),
  },
  wecom: {
    label: t("企业微信"),
    url: { label: t("{channel} Webhook 地址", { channel: t("企业微信") }), placeholder: "https://qyapi.weixin.qq.com/cgi-bin/webhook/send?key=...", required: true },
    help: t("在企业微信群“群机器人”添加机器人后复制 Webhook 地址。"),
  },
  discord: {
    label: "Discord",
    url: { label: t("{channel} Webhook 地址", { channel: "Discord" }), placeholder: "https://discord.com/api/webhooks/...", required: true },
    help: t("在 Discord 频道“编辑频道 → 整合 → Webhook”新建 Webhook 并复制地址。在部分地区需要电脑配置代理才能送达。"),
  },
  slack: {
    label: "Slack",
    url: { label: t("{channel} Webhook 地址", { channel: "Slack" }), placeholder: "https://hooks.slack.com/services/...", required: true },
    help: t("在 Slack 应用的 Incoming Webhooks 中添加到频道并复制 Webhook 地址。在部分地区需要电脑配置代理才能送达。"),
  },
  telegram: {
    label: "Telegram",
    secret: { label: "Telegram Bot Token", placeholder: "123456789:AA...", required: true },
    target: { label: "Telegram Chat ID", placeholder: t("例如 123456789 或 @频道用户名"), required: true },
    help: t("向 @BotFather 创建机器人获取 Bot Token；先给机器人发一条消息或把它加入群组，再填写 Chat ID（数字，或公开频道的 @用户名）。在部分地区需要电脑配置代理才能送达。"),
  },
  ntfy: {
    label: "ntfy",
    url: { label: t("ntfy 服务器地址"), placeholder: "https://ntfy.sh", required: true },
    target: { label: t("ntfy 主题"), placeholder: t("例如 vibe-keeper-随机字符"), required: true },
    secret: { label: t("ntfy 访问令牌（可选）"), placeholder: "tk_...", required: false },
    fixedUrl: "https://ntfy.sh",
    help: t("在手机安装 ntfy 应用并订阅同一主题即可收到推送，无需注册。ntfy.sh 公共服务上知道主题名的人都能订阅，请使用不易猜到的主题名，或使用自建服务器并设置访问令牌。部分地区访问 ntfy.sh 需要电脑配置代理。"),
  },
  // M10-T114: no fields; phones subscribe themselves from the remote page.
  web_push: {
    label: t("手机网页推送"),
    help: t("在 HTTPS 入口（Tailscale HTTPS、自有服务器 HTTPS 或 Cloudflare 中继）打开的手机网页点击“开启通知”即可订阅，不用安装 App；iPhone 需先添加到主屏幕再从主屏幕打开。没有 Google 服务的安卓手机收不到，可改用 ntfy。"),
  },
});

type Status = { kind: NotificationChannelKind; tone: "info" | "warning" | "danger"; text: string } | null;

export function MessageChannelSettings({ preferences, mutate, busy }: {
  preferences?: WorkspacePreferences | null; mutate: Mutate; busy: boolean;
}) {
  const supported = preferences?.notification_channels !== undefined;
  const [draft, setDraft] = useState<NotificationChannels>(() => notificationChannels(preferences));
  const [reveal, setReveal] = useState<Partial<Record<NotificationChannelKind, boolean>>>({});
  const [open, setOpen] = useState<Partial<Record<NotificationChannelKind, boolean>>>({});
  const [saving, setSaving] = useState<NotificationChannelKind | null>(null);
  const [testing, setTesting] = useState<NotificationChannelKind | null>(null);
  const [status, setStatus] = useState<Status>(null);
  const synced = useRef(JSON.stringify(notificationChannels(preferences)));
  const generation = useRef(0);
  useEffect(() => () => { generation.current++; }, []);
  useEffect(() => {
    const incoming = JSON.stringify(notificationChannels(preferences));
    if (incoming === synced.current) return;
    synced.current = incoming;
    setDraft((current) => (JSON.stringify(current) === incoming ? current : JSON.parse(incoming) as NotificationChannels));
  }, [preferences]);

  const update = (kind: NotificationChannelKind, patch: Partial<NotificationChannels[NotificationChannelKind]>) => {
    setDraft((current) => ({ ...current, [kind]: { ...current[kind], ...patch } }));
    setStatus(null);
  };

  const save = async (kind: NotificationChannelKind) => {
    if (!preferences || !supported || saving || busy) return;
    const meta = channelMeta()[kind];
    // ntfy defaults to the public server when no address was entered.
    const channel = meta.fixedUrl && !draft[kind].webhook_url ? { ...draft[kind], webhook_url: meta.fixedUrl } : draft[kind];
    if (meta.url && channel.webhook_url && !validChannelUrl(kind, channel.webhook_url)) {
      setStatus({ kind, tone: "danger", text: t("{field}必须是官方 https 地址（{placeholder}）。", { field: meta.url.label, placeholder: meta.url.placeholder }) });
      return;
    }
    if (meta.secret && channel.secret && !validChannelSecret(channel.secret, kind)) {
      setStatus({ kind, tone: "danger", text: t("{field}格式不正确或包含不可用字符。", { field: meta.secret.label }) });
      return;
    }
    if (meta.target && channel.target && !validChannelTarget(kind, channel.target)) {
      setStatus({ kind, tone: "danger", text: t("{field}格式不正确。", { field: meta.target.label }) });
      return;
    }
    if (channel.enabled && !channelDeliverable(kind, channel)) {
      setStatus({ kind, tone: "danger", text: t("请先填写完整的{channel}配置再开启。", { channel: meta.label }) });
      return;
    }
    setSaving(kind);
    setStatus(null);
    const current = generation.current;
    const next: WorkspacePreferences = { ...preferences, notification_channels: { ...notificationChannels(preferences), [kind]: channel } };
    try {
      const ok = await mutate(() => saveNotificationChannels(next), t("{channel}通知设置已保存。", { channel: channelMeta()[kind].label }), { updatePreferences: true, deferRefresh: true, refresh: "base" });
      if (current === generation.current && !ok) setStatus({ kind, tone: "danger", text: t("消息通知通道设置未获确认，请刷新状态后重试。") });
    } finally {
      if (current === generation.current) setSaving(null);
    }
  };

  const test = async (kind: NotificationChannelKind) => {
    if (testing || busy || !savedConfigured(kind)) return;
    setTesting(kind);
    setStatus(null);
    const current = generation.current;
    try {
      await sendChannelTest(kind);
      if (current === generation.current) setStatus({ kind, tone: "info", text: t("{channel}测试消息已提交，请到对应群聊或应用查看。", { channel: channelMeta()[kind].label }) });
    } catch {
      if (current === generation.current) setStatus({ kind, tone: "warning", text: t("{channel}测试消息未获确认，请检查开关、配置和网络（部分服务需要代理）。", { channel: channelMeta()[kind].label }) });
    } finally {
      if (current === generation.current) setTesting(null);
    }
  };

  const saved = notificationChannels(preferences);
  const savedConfigured = (kind: NotificationChannelKind) => saved[kind].enabled && channelDeliverable(kind, saved[kind]);
  const dirty = (kind: NotificationChannelKind) => JSON.stringify(draft[kind]) !== JSON.stringify(saved[kind]);
  const summary = (kind: NotificationChannelKind) => {
    if (!supported) return t("当前版本不支持");
    if (saving === kind) return t("正在保存…");
    if (dirty(kind)) return t("有未保存的修改");
    if (!draft[kind].enabled) return t("未开启");
    if (!channelDeliverable(kind, draft[kind])) return t("已开启 · 待完成配置");
    return draft[kind].error_notifications_enabled
      ? t("已开启 · 推送完成、失败和守护暂停")
      : t("已开启 · 不推送错误通知");
  };

  const expanded = (kind: NotificationChannelKind) => open[kind] ?? (draft[kind].enabled || dirty(kind) || status?.kind === kind);

  // ADR0510: the privacy boundary (ADR0116) and network-environment note (ADR0385) in two short sentences.
  return <SettingsGroup className="channel-settings" title={t("推送渠道")} description={t("开启后，完成、失败或守护暂停会推送到该渠道，内容含会话名、项目路径和回复片段，会发给第三方服务。电脑休眠或网络访问不到该服务时推送会失败，可用“发送测试”确认。")}>
    {!supported ? <Notice tone="warning">{t("当前版本不支持消息通知通道，请更新桌面和本机服务。")}</Notice> : null}
    <SettingsCard className="channel-list">
    {NOTIFICATION_CHANNEL_KINDS.map((kind) => <div key={kind} className={`settings-item channel-section ${expanded(kind) ? "expanded" : ""}`} role="group" aria-label={t("{channel}通知设置", { channel: channelMeta()[kind].label })}>
      {/* ADR0502: one row per channel; its settings fold away until the channel is on or opened. */}
      <SettingsRow as="label" title={t("{channel}通知", { channel: channelMeta()[kind].label })} hint={channelMeta()[kind].help} status={summary(kind)}
        control={<>
          <button role="switch" aria-label={t("{channel}通知", { channel: channelMeta()[kind].label })} aria-checked={draft[kind].enabled} className={`switch ${draft[kind].enabled ? "on" : ""}`} disabled={!supported || !isTauri || busy || saving === kind} onClick={() => { update(kind, { enabled: !draft[kind].enabled }); if (!draft[kind].enabled) setOpen(current => ({ ...current, [kind]: true })); }}><span /></button>
          <button type="button" className="icon-button settings-expand" aria-label={t("{channel}详细设置", { channel: channelMeta()[kind].label })} aria-expanded={expanded(kind)} aria-controls={`channel-body-${kind}`}
            onClick={(event) => { event.preventDefault(); setOpen(current => ({ ...current, [kind]: !expanded(kind) })); }}><Icon name="chevron" /></button>
        </>} />
      <div className="channel-body" id={`channel-body-${kind}`} hidden={!expanded(kind)}>
      <SettingsRow as="label" className="notification-error-toggle" title={t("错误通知")} hint={t("回复失败时通过{channel}发送提示；不影响完成、守护暂停或应用内错误记录。", { channel: channelMeta()[kind].label })}
        control={<button role="switch" aria-label={t("{channel}错误通知", { channel: channelMeta()[kind].label })} aria-checked={draft[kind].error_notifications_enabled} className={`switch ${draft[kind].error_notifications_enabled ? "on" : ""}`} disabled={!supported || !draft[kind].enabled || !isTauri || busy || saving === kind} onClick={() => update(kind, { error_notifications_enabled: !draft[kind].error_notifications_enabled })}><span /></button>} />
        <SettingsDetail className="settings-fields">
          {(() => {
            const meta = channelMeta()[kind];
            // Webhook URLs and tokens are credentials; server addresses, topics and chat ids are not.
            const slots = ([["url", "webhook_url"], ["secret", "secret"], ["target", "target"]] as const).filter(([slot]) => meta[slot]);
            const sensitive = (slot: "url" | "secret" | "target") => slot === "secret" || (slot === "url" && !meta.fixedUrl);
            const toggle = slots.find(([slot]) => sensitive(slot))?.[0];
            return slots.map(([slot, key]) => {
              const field = meta[slot]!;
              return <div key={slot} className="settings-field">
                <span className="settings-field-label">{field.label}</span>
                <div className="settings-input-row">
                  <input aria-label={kind === "dingtalk" && slot === "secret" ? t("钉钉加签密钥") : field.label} type={sensitive(slot) && !reveal[kind] ? "password" : "text"} autoComplete="off" spellCheck={false} value={draft[kind][key]} placeholder={field.placeholder} disabled={!supported || busy} onChange={(event) => update(kind, { [key]: event.target.value })} />
                  {slot === toggle ? <button type="button" className="button subtle" aria-label={t("{verb}{channel}地址", { verb: reveal[kind] ? t("隐藏") : t("显示"), channel: meta.label })} onClick={() => setReveal((current) => ({ ...current, [kind]: !current[kind] }))}>{reveal[kind] ? t("隐藏") : t("显示")}</button> : null}
                </div>
              </div>;
            });
          })()}
          <div className="settings-actions">
            <button className="button subtle" disabled={!isTauri || busy || testing === kind || !savedConfigured(kind)} onClick={() => void test(kind)}>{testing === kind ? t("正在发送…") : t("发送测试")}</button>
            <button className="button primary" disabled={!supported || !isTauri || busy || saving === kind || !dirty(kind)} onClick={() => void save(kind)}>{saving === kind ? t("正在保存…") : t("保存")}</button>
          </div>
          {status?.kind === kind ? <Notice tone={status.tone}>{status.text}</Notice> : null}
        </SettingsDetail>
      </div>
    </div>)}
    </SettingsCard>
  </SettingsGroup>;
}
