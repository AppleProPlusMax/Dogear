import assert from "node:assert/strict";
import { test } from "node:test";
import {
  dayKey,
  dayLabel,
  firstLine,
  imageSize,
  itemSub,
  kindLabel,
  lineCount,
  ocrLabel,
  paintWithClasses,
  partClass,
  relativeTime,
  setLru,
  shownSource,
} from "./clipFormat.ts";
import { translate } from "./i18n.ts";

test("firstLine skips leading whitespace and truncates at newline or 200 chars", () => {
  assert.equal(firstLine("   \n\t hello world \r\nsecond"), "hello world");
  assert.equal(firstLine("   \t\r\n  "), "");
  assert.equal(firstLine("a".repeat(250)).length, 200);
});

test("lineCount counts LF, CR, and CRLF consistently", () => {
  assert.equal(lineCount(""), 1);
  assert.equal(lineCount("a\nb\nc"), 3);
  assert.equal(lineCount("a\r\nb\r\nc"), 3);
  assert.equal(lineCount("a\rb\rc"), 3);
});

test("dayKey, dayLabel, and relativeTime format zh-CN and en dates", () => {
  const now = new Date(2026, 5, 15, 14, 30, 0);
  const sameDay = new Date(2026, 5, 15, 14, 29, 30).getTime();
  const fiveMinAgo = new Date(2026, 5, 15, 14, 25, 0).getTime();
  const threeHrAgo = new Date(2026, 5, 15, 11, 30, 0).getTime();
  const yesterday = new Date(2026, 5, 14, 10, 0, 0).getTime();
  const earlierThisYear = new Date(2026, 2, 5, 10, 0, 0).getTime();
  const lastYear = new Date(2025, 11, 20, 10, 0, 0).getTime();

  assert.equal(dayKey(sameDay), "2026-6-15");
  assert.equal(dayLabel(sameDay, now, "zh-CN"), "今天");
  assert.equal(dayLabel(yesterday, now, "zh-CN"), "昨天");
  assert.equal(dayLabel(earlierThisYear, now, "zh-CN"), "3月5日");
  assert.equal(dayLabel(lastYear, now, "zh-CN"), "2025年12月20日");

  assert.equal(dayLabel(sameDay, now, "en"), "Today");
  assert.equal(dayLabel(yesterday, now, "en"), "Yesterday");
  assert.match(dayLabel(earlierThisYear, now, "en"), /Mar\s+5/);
  assert.match(dayLabel(lastYear, now, "en"), /Dec\s+20,\s+2025/);

  assert.equal(relativeTime(sameDay, now.getTime(), "zh-CN"), "刚刚");
  assert.equal(relativeTime(fiveMinAgo, now.getTime(), "zh-CN"), "5 分钟前");
  assert.equal(relativeTime(threeHrAgo, now.getTime(), "en"), "3 hr ago");
  assert.equal(relativeTime(yesterday, now.getTime(), "en"), "Yesterday");
});

test("shownSource hides system host processes and respects toggle", () => {
  assert.equal(shownSource("Code.exe", true), "Code.exe");
  assert.equal(shownSource("Code.exe", false), "");
  assert.equal(shownSource("svchost.exe", true), "");
  assert.equal(shownSource("RuntimeBroker.exe", true), "");
  assert.equal(shownSource("DLLHOST.EXE", true), "");
  assert.equal(shownSource(null, true), "");
});

test("kindLabel, imageSize, ocrLabel, and itemSub format clip metadata", () => {
  const codeClip = {
    kind: "code" as const,
    content: "const x = 1;",
    language: "ts",
    width: null,
    height: null,
    ocrStatus: "none" as const,
    ocrText: null,
    sourceApp: "Code.exe",
  };
  assert.equal(kindLabel(codeClip, "zh-CN"), "TS");
  assert.equal(kindLabel({ kind: "code", language: "other" }, "en"), "Code");
  assert.equal(itemSub(codeClip, true, "zh-CN"), "Code.exe · TS · 12 字");

  const imgClip = {
    kind: "image" as const,
    content: "",
    language: null,
    width: 800,
    height: 600,
    ocrStatus: "done" as const,
    ocrText: "hello",
    sourceApp: "svchost.exe",
  };
  assert.equal(imageSize(imgClip, "en"), "800 × 600");
  assert.equal(imageSize({ width: null, height: null }, "en"), "Image");
  assert.equal(ocrLabel(imgClip, "en"), "Extracted 5 characters");
  assert.equal(itemSub(imgClip, true, "en"), "Image · Extracted 5 characters");
});

test("partClass, paintWithClasses, setLru, and single-pass translate behave cleanly", () => {
  assert.equal(partClass({ text: "x", hit: true, tone: "kw" }), "hit");
  assert.equal(partClass({ text: "const", hit: false, tone: "kw" }), "tok-kw");
  assert.equal(partClass({ text: "plain", hit: false, tone: "" }), undefined);

  const styled = paintWithClasses("const a = 1", "js", "const");
  assert.equal(styled[0].cls, "hit");
  assert.equal(styled.find((p) => p.text === "1")?.cls, "tok-num");

  const map = new Map<string, number>();
  setLru(map, "a", 1, 2);
  setLru(map, "b", 2, 2);
  setLru(map, "a", 10, 2);
  setLru(map, "c", 3, 2);
  assert.deepEqual([...map.entries()], [
    ["a", 10],
    ["c", 3],
  ]);

  // Single-pass translate must not expand placeholder syntax inside substituted values
  assert.equal(
    translate("en", "itemCount", { shortcut: "{limit}", n: 1, limit: 200 }),
    "{limit} · 1 / 200 items",
  );
});
