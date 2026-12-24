import { localDateTime, nativeMessageDate } from "./MessageTime";
import { activeI18n, useI18n, type I18n } from "../i18n";

export function sessionTimestamp(value?: string, i18n: I18n = activeI18n()) {
  const date = nativeMessageDate(value);
  if (!date) return null;
  const two = (part: number) => String(part).padStart(2, "0");
  const offset = -date.getTimezoneOffset();
  const zone = `UTC${offset < 0 ? "-" : "+"}${two(Math.floor(Math.abs(offset) / 60))}:${two(Math.abs(offset) % 60)}`;
  const label = i18n.locale === "en-US"
    ? new Intl.DateTimeFormat("en-US", { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit", hourCycle: "h23" }).format(date)
    : `${date.getFullYear() === new Date().getFullYear() ? "" : `${date.getFullYear()}年`}${date.getMonth() + 1}月${date.getDate()}日 ${two(date.getHours())}:${two(date.getMinutes())}`;
  return {
    iso: date.toISOString(),
    label,
    detail: i18n.t("{time}（本地时区，{zone}）", { time: localDateTime(date), zone }),
  };
}

export function SessionTime({ updatedAt }: { updatedAt?: string }) {
  const i18n = useI18n();
  const timestamp = sessionTimestamp(updatedAt, i18n);
  if (!timestamp) return <span className="session-updated-time">{i18n.t("更新时间未知")}</span>;
  const description = i18n.t("最近更新：{time}", { time: timestamp.detail });
  return <time className="session-updated-time" dateTime={timestamp.iso} title={description} aria-label={description}>{timestamp.label}</time>;
}
