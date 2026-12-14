import { translate, type AppLocale } from "./i18n.ts";
import { paint, type PaintMode, type Piece } from "./richText.ts";

export interface FormattableClip {
  kind: "text" | "link" | "code" | "image";
  content: string;
  language: string | null;
  width: number | null;
  height: number | null;
  ocrStatus: "none" | "pending" | "done" | "empty" | "failed";
  ocrText: string | null;
  sourceApp: string | null;
}

export type StyledPiece = {
  text: string;
  cls: string | undefined;
};

export const LANGUAGE_NAMES: Record<string, string> = {
  js: "JS",
  ts: "TS",
  python: "Python",
  shell: "Shell",
  html: "HTML",
  css: "CSS",
  rust: "Rust",
  go: "Go",
  java: "Java",
  json: "JSON",
  sql: "SQL",
  c: "C",
  cpp: "C++",
  other: "",
};

const HIDDEN_SOURCES = new Set(["svchost.exe", "runtimebroker.exe", "dllhost.exe"]);

const EN_MONTH_DAY = new Intl.DateTimeFormat("en", { month: "short", day: "numeric" });
const EN_FULL_DATE = new Intl.DateTimeFormat("en", { year: "numeric", month: "short", day: "numeric" });

export function firstLine(content: string): string {
  let start = 0;
  while (start < content.length) {
    const code = content.charCodeAt(start);
    if (code !== 32 && code !== 9 && code !== 10 && code !== 13) break;
    start += 1;
  }
  if (start >= content.length) return "";
  let end = start;
  const limit = Math.min(content.length, start + 200);
  while (end < limit) {
    const code = content.charCodeAt(end);
    if (code === 10 || code === 13) break;
    end += 1;
  }
  return content.slice(start, end).trim();
}

export function lineCount(content: string): number {
  let count = 1;
  for (let index = 0; index < content.length; index += 1) {
    const code = content.charCodeAt(index);
    if (code === 10) count += 1;
    else if (code === 13) {
      count += 1;
      if (content.charCodeAt(index + 1) === 10) index += 1;
    }
  }
  return count;
}

export function dayKey(createdAt: number): string {
  const date = new Date(createdAt);
  return `${date.getFullYear()}-${date.getMonth() + 1}-${date.getDate()}`;
}

export function dayLabel(createdAt: number, now: Date, locale: AppLocale): string {
  const date = new Date(createdAt);
  const utcDay = (value: Date) => Date.UTC(value.getFullYear(), value.getMonth(), value.getDate());
  const diffDays = Math.round((utcDay(now) - utcDay(date)) / 86_400_000);
  if (diffDays <= 0) return translate(locale, "today");
  if (diffDays === 1) return translate(locale, "yesterday");
  const sameYear = date.getFullYear() === now.getFullYear();
  if (locale === "en") {
    return (sameYear ? EN_MONTH_DAY : EN_FULL_DATE).format(date);
  }
  const md = translate(locale, "monthDay", { m: date.getMonth() + 1, d: date.getDate() });
  return sameYear ? md : `${date.getFullYear()}年${md}`;
}

export function relativeTime(createdAt: number, nowMs: number, locale: AppLocale): string {
  const delta = Math.max(0, nowMs - createdAt);
  const minutes = Math.floor(delta / 60_000);
  if (minutes < 1) return translate(locale, "justNow");
  if (minutes < 60) return translate(locale, "minutesAgo", { n: minutes });
  const hours = Math.floor(minutes / 60);
  if (hours < 24) return translate(locale, "hoursAgo", { n: hours });
  return dayLabel(createdAt, new Date(nowMs), locale);
}

export function kindLabel(clip: Pick<FormattableClip, "kind" | "language">, locale: AppLocale): string {
  if (clip.kind === "link") return translate(locale, "kindLink");
  if (clip.kind === "image") return translate(locale, "kindImage");
  if (clip.kind === "code") {
    const name = clip.language && clip.language !== "other" ? LANGUAGE_NAMES[clip.language] : "";
    return name || translate(locale, "kindCode");
  }
  return translate(locale, "kindText");
}

export function imageSize(clip: Pick<FormattableClip, "width" | "height">, locale: AppLocale): string {
  if (!clip.width || !clip.height) return translate(locale, "kindImage");
  return `${clip.width} × ${clip.height}`;
}

/** 图片的副标题承担状态提示，所以识别中、失败这些都显示在这里。 */
export function ocrLabel(clip: Pick<FormattableClip, "ocrStatus" | "ocrText">, locale: AppLocale): string {
  if (clip.ocrStatus === "pending") return translate(locale, "ocrPending");
  if (clip.ocrStatus === "failed") return translate(locale, "ocrFailed");
  if (clip.ocrStatus === "empty") return translate(locale, "ocrEmpty");
  if (clip.ocrStatus === "done") return translate(locale, "ocrDone", { n: (clip.ocrText ?? "").length });
  return "";
}

/** 这些进程名是系统宿主，不是用户复制时所在的程序。旧记录里可能还存着它们。 */
export function shownSource(sourceApp: string | null, showSource: boolean): string {
  if (!showSource || !sourceApp) return "";
  if (HIDDEN_SOURCES.has(sourceApp.toLowerCase())) return "";
  return sourceApp;
}

export function itemSub(clip: FormattableClip, showSource: boolean, locale: AppLocale): string {
  let body: string;
  if (clip.kind !== "image") {
    body = translate(locale, "itemMeta", { kind: kindLabel(clip, locale), n: clip.content.length });
  } else {
    const status = ocrLabel(clip, locale);
    body = status ? translate(locale, "imageMeta", { status }) : translate(locale, "kindImage");
  }
  const source = shownSource(clip.sourceApp, showSource);
  return source ? `${source} · ${body}` : body;
}

export function partClass(part: Piece): string | undefined {
  if (part.hit) return "hit";
  if (part.tone === "key") return "tok-key";
  if (part.tone === "str") return "tok-str";
  if (part.tone === "num") return "tok-num";
  if (part.tone === "bool") return "tok-bool";
  if (part.tone === "kw") return "tok-kw";
  if (part.tone === "note") return "tok-note";
  if (part.tone === "attr") return "tok-attr";
  return undefined;
}

export function paintWithClasses(text: string, mode: PaintMode, queryLower: string): StyledPiece[] {
  return paint(text, mode, queryLower).map((part) => ({
    text: part.text,
    cls: partClass(part),
  }));
}

export function setLru<K, V>(map: Map<K, V>, key: K, value: V, limit: number): void {
  if (map.has(key)) map.delete(key);
  map.set(key, value);
  if (map.size > limit) {
    const oldest = map.keys().next().value;
    if (oldest !== undefined) map.delete(oldest);
  }
}
