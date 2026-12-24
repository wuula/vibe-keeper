import { translate as t } from "../i18n";
/** Native timestamps must include an explicit offset; never interpret missing times as now. */
export function nativeMessageDate(value?: string): Date | null {
  if (!value || value.length > 64) return null;
  const parts = /^(\d{4})-(\d{2})-(\d{2})[Tt](\d{2}):(\d{2}):(\d{2})(?:\.\d+)?([Zz]|[+-]\d{2}:\d{2})$/.exec(value);
  if (!parts) return null;
  const [, year, month, day, hour, minute, second, zone] = parts;
  const leap = Number(year) % 4 === 0 && (Number(year) % 100 !== 0 || Number(year) % 400 === 0);
  const days = [31, leap ? 29 : 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
  if (Number(month) < 1 || Number(month) > 12 || Number(day) < 1 || Number(day) > days[Number(month) - 1]
    || Number(hour) > 23 || Number(minute) > 59 || Number(second) > 59
    || (zone.length > 1 && (Number(zone.slice(1, 3)) > 23 || Number(zone.slice(4)) > 59))) return null;
  const date = new Date(value.toUpperCase());
  return Number.isFinite(date.getTime()) ? date : null;
}

export function localDateTime(date: Date): string {
  const two = (value: number) => String(value).padStart(2, "0");
  return `${String(date.getFullYear()).padStart(4, "0")}-${two(date.getMonth() + 1)}-${two(date.getDate())} ${two(date.getHours())}:${two(date.getMinutes())}:${two(date.getSeconds())}`;
}

export function MessageTime({ recordedAt, ongoing = false, pending = false }: {
  recordedAt?: string; ongoing?: boolean; pending?: boolean;
}) {
  const date = nativeMessageDate(recordedAt);
  const label = ongoing ? t("更新于") : t("完成于");
  if (pending || !date) return <span className="message-time">{pending ? t("完成时间待确认") : ongoing ? t("更新时间未知") : t("完成时间未知")}</span>;
  const text = localDateTime(date);
  return <time className="message-time" dateTime={date.toISOString()} title={t("{label} {time}（本地时区）", { label, time: text })}>{label} {text}</time>;
}
