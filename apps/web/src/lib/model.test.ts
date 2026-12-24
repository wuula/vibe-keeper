import { describe, expect, it } from "vitest";
import { browserPreview, catalogReplyStatus, channelDeliverable, emptyNotificationChannels, notificationChannels, systemErrorNotificationsEnabled, validChannelSecret, validChannelTarget, validChannelUrl } from "./model";

describe("notification channel validation", () => {
  it("keeps failed-reply notifications enabled by default", () => {
    expect(browserPreview().preferences?.error_notifications_enabled).toBe(true);
    expect(systemErrorNotificationsEnabled(browserPreview().preferences)).toBe(true);
    expect(notificationChannels(undefined).dingtalk.error_notifications_enabled).toBe(true);
  });

  it("accepts only the official https endpoints", () => {
    expect(validChannelUrl("dingtalk", "https://oapi.dingtalk.com/robot/send?access_token=abc")).toBe(true);
    expect(validChannelUrl("wecom", "https://qyapi.weixin.qq.com/cgi-bin/webhook/send?key=abc")).toBe(true);
    for (const value of [
      "",
      "http://oapi.dingtalk.com/robot/send?access_token=abc",
      "https://oapi.dingtalk.com/robot/send",
      "https://oapi.dingtalk.com/robot/send?access_token=",
      "https://oapi.dingtalk.com/robot/send?access_token=abc&x=1",
      "https://evil.example.com/robot/send?access_token=abc",
      " https://oapi.dingtalk.com/robot/send?access_token=abc",
    ]) {
      expect(validChannelUrl("dingtalk", value), value).toBe(false);
    }
    expect(validChannelUrl("wecom", "https://oapi.dingtalk.com/robot/send?access_token=abc")).toBe(false);
  });

  it("bounds the signing secret and fills missing channels", () => {
    expect(validChannelSecret("SEC0123456789")).toBe(true);
    expect(validChannelSecret("bad\nsecret")).toBe(false);
    expect(validChannelSecret("a".repeat(257))).toBe(false);
    expect(notificationChannels(undefined)).toEqual(emptyNotificationChannels());
    expect(notificationChannels({ notification_channels: { dingtalk: { enabled: true, webhook_url: "u", secret: "s" } } } as never).wecom)
      .toEqual({ enabled: false, error_notifications_enabled: true, webhook_url: "", secret: "", target: "" });
    expect(notificationChannels({ error_notifications_enabled: false, notification_channels: { dingtalk: { enabled: true } } } as never).dingtalk.error_notifications_enabled).toBe(false);
  });

  it("validates the Discord, Slack, Telegram and ntfy fields like the Service (ADR0385)", () => {
    expect(validChannelUrl("discord", "https://discord.com/api/webhooks/123/abc-DEF_9")).toBe(true);
    expect(validChannelUrl("discord", "https://discord.com.evil.com/api/webhooks/1/x")).toBe(false);
    expect(validChannelUrl("discord", "https://discord.com/api/webhooks/1/x?wait=true")).toBe(false);
    expect(validChannelUrl("slack", "https://hooks.slack.com/services/T0/B0/XYZ")).toBe(true);
    expect(validChannelUrl("slack", "https://hooks.slack.com/services/T0/B0")).toBe(false);
    expect(validChannelUrl("telegram", "")).toBe(true);
    expect(validChannelUrl("ntfy", "https://ntfy.sh")).toBe(true);
    for (const value of ["http://ntfy.sh", "https://ntfy.sh/", "https://ntfy.sh/topic", "https://ntfy:1"]) expect(validChannelUrl("ntfy", value), value).toBe(false);
    const token = `123456789:${"A".repeat(35)}`;
    expect(validChannelSecret(token, "telegram")).toBe(true);
    expect(validChannelSecret("", "telegram")).toBe(false);
    expect(validChannelSecret("tk abc", "ntfy")).toBe(false);
    expect(validChannelTarget("telegram", "-1001234567890")).toBe(true);
    expect(validChannelTarget("telegram", "@vibe_alerts")).toBe(true);
    expect(validChannelTarget("telegram", "@ab")).toBe(false);
    expect(validChannelTarget("ntfy", "vibe-keeper")).toBe(true);
    expect(validChannelTarget("ntfy", "a/b")).toBe(false);
    expect(validChannelTarget("discord", "x")).toBe(false);
    expect(channelDeliverable("telegram", { enabled: true, error_notifications_enabled: true, webhook_url: "", secret: token, target: "@vibe_alerts" })).toBe(true);
    expect(channelDeliverable("ntfy", { enabled: true, error_notifications_enabled: true, webhook_url: "https://ntfy.sh", secret: "", target: "" })).toBe(false);
    // M10-T114: phone web push has no fields at all.
    expect(channelDeliverable("web_push", { enabled: true, error_notifications_enabled: true, webhook_url: "", secret: "", target: "" })).toBe(true);
    expect(channelDeliverable("web_push", { enabled: true, error_notifications_enabled: true, webhook_url: "https://x.example", secret: "", target: "" })).toBe(false);
  });
});

describe("ADR0423/ADR0551 catalog reply status", () => {
  it("shows only a fresh in-progress reply", () => {
    expect(catalogReplyStatus("working", false)).toBe("working");
    for (const status of ["completed", "idle", "failed", "closed", "unknown"] as const) expect(catalogReplyStatus(status, false)).toBeNull();
    expect(catalogReplyStatus("working", true)).toBeNull();
    expect(catalogReplyStatus("completed", true)).toBeNull();
    expect(catalogReplyStatus(undefined, false)).toBeNull();
  });
});
