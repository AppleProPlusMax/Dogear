import { SEARCH_CHARS } from "./listWindow.ts";

export type Tone = "" | "key" | "str" | "num" | "bool" | "kw" | "note" | "attr";

export type Piece = {
  text: string;
  hit: boolean;
  tone: Tone;
};

export type PaintMode = "plain" | "json" | "sql" | "js" | "ts" | "java" | "python" | "html" | "css" | "c" | "cpp";

export const MAX_HIGHLIGHT_MATCHES = 256;

const PAINT_MODES = new Set<string>(["json", "sql", "js", "ts", "java", "python", "html", "css", "c", "cpp"]);

export function toPaintMode(language: string | null): PaintMode {
  return language && PAINT_MODES.has(language) ? (language as PaintMode) : "plain";
}

const SQL_WORDS = new Set([
  "select",
  "insert",
  "update",
  "delete",
  "with",
  "create",
  "alter",
  "drop",
  "from",
  "where",
  "having",
  "limit",
  "offset",
  "values",
  "join",
  "union",
  "set",
  "and",
  "or",
  "into",
  "table",
  "group",
  "order",
  "by",
  "left",
  "right",
  "inner",
  "outer",
  "cross",
  "full",
]);

export function paint(text: string, mode: PaintMode, queryLower: string): Piece[] {
  const color = mode !== "plain" && text.length > 0 && text.length <= SEARCH_CHARS;
  const base = color ? colorize(text, mode) : [plain(text)];
  if (!queryLower) return base.filter((part) => part.text);
  const matches = findMatches(text.slice(0, SEARCH_CHARS), queryLower);
  if (matches.length === 0) return base.filter((part) => part.text);
  const out: Piece[] = [];
  let seen = 0;
  let matchIndex = 0;
  for (const part of base) {
    const partStart = seen;
    const partEnd = seen + part.text.length;
    seen = partEnd;
    if (partStart >= SEARCH_CHARS || matchIndex >= matches.length) {
      out.push(part);
      continue;
    }
    let cursor = partStart;
    while (matchIndex < matches.length && matches[matchIndex][1] <= partStart) {
      matchIndex += 1;
    }
    while (matchIndex < matches.length && matches[matchIndex][0] < partEnd) {
      const [mStart, mEnd] = matches[matchIndex];
      const hitStart = Math.max(cursor, mStart);
      const hitEnd = Math.min(partEnd, mEnd);
      if (hitStart > cursor) {
        out.push({ text: part.text.slice(cursor - partStart, hitStart - partStart), hit: false, tone: part.tone });
      }
      if (hitEnd > hitStart) {
        out.push({ text: part.text.slice(hitStart - partStart, hitEnd - partStart), hit: true, tone: part.tone });
      }
      cursor = hitEnd;
      if (mEnd <= partEnd) matchIndex += 1;
      else break;
    }
    if (cursor < partEnd) {
      out.push({ text: part.text.slice(cursor - partStart), hit: false, tone: part.tone });
    }
  }
  return out.filter((part) => part.text);
}

function plain(text: string): Piece {
  return { text, hit: false, tone: "" };
}

function findMatches(head: string, queryLower: string): [number, number][] {
  const ranges: [number, number][] = [];
  if (!queryLower || !head) return ranges;
  const lowered = head.toLowerCase();
  if (lowered.length === head.length) {
    if (queryLower.length > head.length) return ranges;
    let from = 0;
    while (from <= lowered.length - queryLower.length) {
      const at = lowered.indexOf(queryLower, from);
      if (at < 0) break;
      const end = at + queryLower.length;
      if (ranges.length > 0 && at <= ranges[ranges.length - 1][1]) {
        ranges[ranges.length - 1][1] = Math.max(ranges[ranges.length - 1][1], end);
      } else {
        if (ranges.length >= MAX_HIGHLIGHT_MATCHES) break;
        ranges.push([at, end]);
      }
      from = end;
    }
    return ranges;
  }
  // 某些 Unicode 字符（如土耳其语 İ → i\u0307）小写化后 UTF-16 长度会变化，建立映射表保证不漏高亮。
  const lowerStartToOrig: number[] = [];
  const lowerEndToOrig: number[] = [];
  let folded = "";
  for (let i = 0; i < head.length; ) {
    const cp = head.codePointAt(i)!;
    const step = cp > 0xffff ? 2 : 1;
    const piece = head.slice(i, i + step).toLowerCase();
    for (let k = 0; k < piece.length; k += 1) {
      lowerStartToOrig.push(i);
      lowerEndToOrig.push(i + step);
    }
    folded += piece;
    i += step;
  }
  let from = 0;
  while (from <= folded.length - queryLower.length) {
    const at = folded.indexOf(queryLower, from);
    if (at < 0) break;
    const origStart = lowerStartToOrig[at];
    const origEnd = lowerEndToOrig[at + queryLower.length - 1];
    if (ranges.length > 0 && origStart <= ranges[ranges.length - 1][1]) {
      ranges[ranges.length - 1][1] = Math.max(ranges[ranges.length - 1][1], origEnd);
    } else {
      if (ranges.length >= MAX_HIGHLIGHT_MATCHES) break;
      ranges.push([origStart, origEnd]);
    }
    from = at + queryLower.length;
  }
  return ranges;
}

export function colorizeJson(text: string): Piece[] {
  const out: Piece[] = [];
  let index = 0;
  let plainAt = 0;
  const flush = (end: number) => {
    if (end > plainAt) out.push(plain(text.slice(plainAt, end)));
    plainAt = end;
  };
  while (index < text.length) {
    const ch = text[index];
    if (ch === '"') {
      const start = index;
      index += 1;
      while (index < text.length) {
        if (text[index] === "\\") {
          index = Math.min(text.length, index + 2);
          continue;
        }
        if (text[index] === '"') {
          index += 1;
          break;
        }
        index += 1;
      }
      let look = index;
      while (look < text.length && text[look] <= " ") look += 1;
      flush(start);
      out.push({ text: text.slice(start, index), hit: false, tone: text[look] === ":" ? "key" : "str" });
      plainAt = index;
      continue;
    }
    if ((ch === "-" && isDigit(text[index + 1] ?? "")) || isDigit(ch)) {
      const start = index;
      index = consumeNumber(text, ch === "-" ? index + 1 : index);
      flush(start);
      out.push({ text: text.slice(start, index), hit: false, tone: "num" });
      plainAt = index;
      continue;
    }
    const word = jsonWord(text, index);
    if (word) {
      flush(index);
      out.push({ text: word, hit: false, tone: "bool" });
      index += word.length;
      plainAt = index;
      continue;
    }
    index += 1;
  }
  flush(text.length);
  return out;
}

function jsonWord(text: string, index: number): string {
  for (const word of ["true", "false", "null"]) {
    if (!text.startsWith(word, index)) continue;
    const prev = index > 0 ? text[index - 1] : "";
    const next = text[index + word.length] ?? "";
    if (isIdent(prev) || isIdent(next)) continue;
    return word;
  }
  return "";
}

export function colorizeSql(text: string): Piece[] {
  const out: Piece[] = [];
  let index = 0;
  let plainAt = 0;
  const flush = (end: number) => {
    if (end > plainAt) out.push(plain(text.slice(plainAt, end)));
    plainAt = end;
  };
  while (index < text.length) {
    const ch = text[index];
    if (ch === "'" || ch === '"' || ch === "`") {
      const quote = ch;
      index += 1;
      while (index < text.length) {
        if (quote !== "`" && text[index] === "\\" && index + 1 < text.length) {
          index += 2;
          continue;
        }
        if (text[index] === quote) {
          index += 1;
          if (text[index] === quote) {
            index += 1;
            continue;
          }
          break;
        }
        index += 1;
      }
      continue;
    }
    if (ch === "-" && text[index + 1] === "-") {
      while (index < text.length && text[index] !== "\n") index += 1;
      continue;
    }
    if (ch === "/" && text[index + 1] === "*") {
      index += 2;
      while (index < text.length && !(text[index] === "*" && text[index + 1] === "/")) index += 1;
      if (index < text.length) index += 2;
      continue;
    }
    if (isIdent(ch)) {
      const start = index;
      index += 1;
      while (index < text.length && isIdent(text[index])) index += 1;
      const word = text.slice(start, index);
      if (SQL_WORDS.has(word.toLowerCase())) {
        flush(start);
        out.push({ text: word, hit: false, tone: "kw" });
        plainAt = index;
      }
      continue;
    }
    index += 1;
  }
  flush(text.length);
  return out;
}

function isDigit(ch: string): boolean {
  return ch >= "0" && ch <= "9";
}

function isIdent(ch: string): boolean {
  return (ch >= "A" && ch <= "Z") || (ch >= "a" && ch <= "z") || (ch >= "0" && ch <= "9") || ch === "_";
}

const JS_WORDS = words(
  "await async break case catch class const continue debugger default delete do else export extends finally for from function if import in instanceof let new of return static super switch this throw try typeof var void while with yield true false null undefined",
);
const TS_WORDS = words(
  `${[...JS_WORDS].join(" ")} interface type implements public private protected readonly enum namespace declare abstract as satisfies infer keyof`,
);
const JAVA_WORDS = words(
  "abstract assert boolean break byte case catch char class const continue default do double else enum extends final finally float for goto if implements import instanceof int interface long native new package private protected public return short static strictfp super switch synchronized this throw throws transient try void volatile while true false null",
);
const C_WORDS = words(
  "auto break case char const continue default do double else enum extern float for goto if include define ifdef ifndef elif endif undef pragma inline int long register restrict return short signed sizeof static struct switch typedef union unsigned void volatile while true false NULL",
);
const CPP_WORDS = words(
  `${[...C_WORDS].join(" ")} alignas alignof and and_eq asm bitand bitor bool catch class compl constexpr const_cast decltype delete dynamic_cast explicit export friend mutable namespace new noexcept not not_eq nullptr operator or or_eq private protected public reinterpret_cast static_assert static_cast template this thread_local throw try typename using virtual wchar_t xor xor_eq cout cin endl`,
);
const PYTHON_WORDS = words(
  "and as assert async await break class continue def del elif else except finally for from global if import in is lambda nonlocal not or pass raise return try while with yield True False None",
);

function words(list: string): Set<string> {
  return new Set(list.split(/\s+/).filter(Boolean));
}

function colorize(text: string, mode: PaintMode): Piece[] {
  switch (mode) {
    case "json":
      return colorizeJson(text);
    case "sql":
      return colorizeSql(text);
    case "html":
      return colorizeHtml(text);
    case "css":
      return colorizeCss(text);
    case "python":
      return colorizeFamily(text, PYTHON_WORDS, { hash: "comment", template: false, slashComments: false });
    case "js":
      return colorizeFamily(text, JS_WORDS, { hash: "none", template: true, slashComments: true });
    case "ts":
      return colorizeFamily(text, TS_WORDS, { hash: "none", template: true, slashComments: true });
    case "java":
      return colorizeFamily(text, JAVA_WORDS, { hash: "none", template: false, slashComments: true });
    case "c":
      return colorizeFamily(text, C_WORDS, { hash: "directive", template: false, slashComments: true });
    case "cpp":
      return colorizeFamily(text, CPP_WORDS, { hash: "directive", template: false, slashComments: true });
    default:
      return [plain(text)];
  }
}

function colorizeFamily(
  text: string,
  keywords: Set<string>,
  options: { hash: "none" | "comment" | "directive"; template: boolean; slashComments: boolean },
): Piece[] {
  const out: Piece[] = [];
  let index = 0;
  let plainAt = 0;
  const flush = (end: number) => {
    if (end > plainAt) out.push(plain(text.slice(plainAt, end)));
    plainAt = end;
  };
  while (index < text.length) {
    const ch = text[index];
    if (options.hash === "comment" && ch === "#") {
      const start = index;
      while (index < text.length && text[index] !== "\n") index += 1;
      flush(start);
      out.push({ text: text.slice(start, index), hit: false, tone: "note" });
      plainAt = index;
      continue;
    }
    if (options.hash === "directive" && ch === "#") {
      flush(index);
      out.push({ text: "#", hit: false, tone: "kw" });
      index += 1;
      plainAt = index;
      continue;
    }
    if (options.slashComments && ch === "/" && text[index + 1] === "/") {
      const start = index;
      while (index < text.length && text[index] !== "\n") index += 1;
      flush(start);
      out.push({ text: text.slice(start, index), hit: false, tone: "note" });
      plainAt = index;
      continue;
    }
    if (options.slashComments && ch === "/" && text[index + 1] === "*") {
      const start = index;
      index += 2;
      while (index < text.length && !(text[index] === "*" && text[index + 1] === "/")) index += 1;
      if (index < text.length) index += 2;
      flush(start);
      out.push({ text: text.slice(start, index), hit: false, tone: "note" });
      plainAt = index;
      continue;
    }
    const prefix = options.hash === "comment" ? quotePrefix(text, index) : 0;
    const quoteAt = index + prefix;
    const quote = text[quoteAt];
    if (quote === "'" || quote === '"') {
      const start = index;
      index = consumeQuoted(text, quoteAt, quote);
      flush(start);
      out.push({ text: text.slice(start, index), hit: false, tone: "str" });
      plainAt = index;
      continue;
    }
    if (options.template && ch === "`") {
      const start = index;
      index = consumeQuoted(text, index, "`");
      flush(start);
      out.push({ text: text.slice(start, index), hit: false, tone: "str" });
      plainAt = index;
      continue;
    }
    if (ch >= "0" && ch <= "9" && !isIdent(index > 0 ? text[index - 1] : "")) {
      const start = index;
      index = consumeNumber(text, index);
      flush(start);
      out.push({ text: text.slice(start, index), hit: false, tone: "num" });
      plainAt = index;
      continue;
    }
    if (isIdent(ch)) {
      const start = index;
      index += 1;
      while (index < text.length && isIdent(text[index])) index += 1;
      const word = text.slice(start, index);
      if (keywords.has(word)) {
        flush(start);
        out.push({ text: word, hit: false, tone: "kw" });
        plainAt = index;
      }
      continue;
    }
    index += 1;
  }
  flush(text.length);
  return out;
}

function quotePrefix(text: string, index: number): number {
  const sample = text.slice(index, index + 3).toLowerCase();
  for (const prefix of ["rf", "fr", "rb", "br", "f", "r", "b", "u"]) {
    if (!sample.startsWith(prefix)) continue;
    const mark = text[index + prefix.length];
    if (mark === "'" || mark === '"') return prefix.length;
  }
  return 0;
}

function consumeQuoted(text: string, index: number, quote: string): number {
  const triple = (quote === "'" || quote === '"') && text.startsWith(quote.repeat(3), index);
  const closer = triple ? quote.repeat(3) : quote;
  let cursor = index + closer.length;
  while (cursor < text.length) {
    if (text[cursor] === "\\") {
      cursor = Math.min(text.length, cursor + 2);
      continue;
    }
    if (text.startsWith(closer, cursor)) return cursor + closer.length;
    cursor += 1;
  }
  return text.length;
}

function consumeNumber(text: string, index: number): number {
  let cursor = index;
  if (text[cursor] === "0" && (text[cursor + 1] === "x" || text[cursor + 1] === "X")) {
    cursor += 2;
    while (cursor < text.length && isHex(text[cursor])) cursor += 1;
    return cursor;
  }
  while (cursor < text.length && isDigit(text[cursor])) cursor += 1;
  if (text[cursor] === "." && (cursor === index || isDigit(text[cursor + 1] ?? ""))) {
    cursor += 1;
    while (cursor < text.length && isDigit(text[cursor])) cursor += 1;
  }
  if (text[cursor] === "e" || text[cursor] === "E") {
    let exp = cursor + 1;
    if (text[exp] === "+" || text[exp] === "-") exp += 1;
    if (isDigit(text[exp] ?? "")) {
      cursor = exp + 1;
      while (cursor < text.length && isDigit(text[cursor])) cursor += 1;
    }
  }
  return cursor;
}

function colorizeCss(text: string): Piece[] {
  const out: Piece[] = [];
  let index = 0;
  let plainAt = 0;
  let depth = 0;
  const flush = (end: number) => {
    if (end > plainAt) out.push(plain(text.slice(plainAt, end)));
    plainAt = end;
  };
  while (index < text.length) {
    const ch = text[index];
    if (ch === "/" && text[index + 1] === "*") {
      const start = index;
      index += 2;
      while (index < text.length && !(text[index] === "*" && text[index + 1] === "/")) index += 1;
      if (index < text.length) index += 2;
      flush(start);
      out.push({ text: text.slice(start, index), hit: false, tone: "note" });
      plainAt = index;
      continue;
    }
    if (ch === "'" || ch === '"') {
      const start = index;
      index = consumeQuoted(text, index, ch);
      flush(start);
      out.push({ text: text.slice(start, index), hit: false, tone: "str" });
      plainAt = index;
      continue;
    }
    if (ch === "@") {
      const start = index;
      index += 1;
      while (index < text.length && (isIdent(text[index]) || text[index] === "-")) index += 1;
      flush(start);
      out.push({ text: text.slice(start, index), hit: false, tone: "kw" });
      plainAt = index;
      continue;
    }
    if (ch === "!") {
      let look = index + 1;
      while (look < text.length && text[look] <= " ") look += 1;
      if (text.startsWith("important", look) && !isIdent(text[look + 9] ?? "")) {
        const start = index;
        index = look + "important".length;
        flush(start);
        out.push({ text: text.slice(start, index), hit: false, tone: "kw" });
        plainAt = index;
        continue;
      }
    }
    if (ch === "#") {
      const end = hexColorEnd(text, index + 1);
      if (end > index + 1) {
        const start = index;
        index = end;
        flush(start);
        out.push({ text: text.slice(start, index), hit: false, tone: "num" });
        plainAt = index;
        continue;
      }
    }
    if (isCssNumberStart(text, index)) {
      const start = index;
      index = consumeCssNumber(text, index);
      flush(start);
      out.push({ text: text.slice(start, index), hit: false, tone: "num" });
      plainAt = index;
      continue;
    }
    if (
      isIdent(ch) ||
      (ch === "-" && (isIdent(text[index + 1] ?? "") || (text[index + 1] === "-" && isIdent(text[index + 2] ?? ""))))
    ) {
      const start = index;
      index += 1;
      while (index < text.length && (isIdent(text[index]) || text[index] === "-")) index += 1;
      let look = index;
      while (look < text.length && text[look] <= " ") look += 1;
      const property = depth > 0 && text[look] === ":";
      flush(start);
      out.push({ text: text.slice(start, index), hit: false, tone: property ? "attr" : "key" });
      plainAt = index;
      continue;
    }
    if (ch === "{") depth += 1;
    if (ch === "}") depth = Math.max(0, depth - 1);
    index += 1;
  }
  flush(text.length);
  return out;
}

function hexColorEnd(text: string, index: number): number {
  let cursor = index;
  while (cursor < text.length && isHex(text[cursor])) cursor += 1;
  const length = cursor - index;
  if ((length === 3 || length === 4 || length === 6 || length === 8) && !isIdent(text[cursor] ?? "")) return cursor;
  return index;
}

function isCssNumberStart(text: string, index: number): boolean {
  const ch = text[index];
  const prev = index > 0 ? text[index - 1] : "";
  if (isDigit(ch)) return !isIdent(prev);
  if (ch === ".") return !isIdent(prev) && isDigit(text[index + 1] ?? "");
  if (ch === "-") {
    if (isIdent(prev) || prev === "-") return false;
    const next = text[index + 1] ?? "";
    return isDigit(next) || (next === "." && isDigit(text[index + 2] ?? ""));
  }
  return false;
}

function consumeCssNumber(text: string, index: number): number {
  const start = text[index] === "-" ? index + 1 : index;
  const cursor = consumeNumber(text, start);
  if (text[cursor] === "%") return cursor + 1;
  let end = cursor;
  while (end < text.length && isIdent(text[end])) end += 1;
  const unit = text.slice(cursor, end).toLowerCase();
  if (unit && CSS_UNITS.has(unit)) return end;
  return cursor;
}

const CSS_UNITS = new Set(["px", "em", "rem", "vh", "vw", "vmin", "vmax", "ch", "ex", "pt", "pc", "cm", "mm", "in", "deg", "rad", "turn", "s", "ms", "fr"]);

function colorizeHtml(text: string): Piece[] {
  const out: Piece[] = [];
  let index = 0;
  let plainAt = 0;
  const flush = (end: number) => {
    if (end > plainAt) out.push(plain(text.slice(plainAt, end)));
    plainAt = end;
  };
  while (index < text.length) {
    if (text.startsWith("<!--", index)) {
      const start = index;
      const end = text.indexOf("-->", index + 4);
      index = end < 0 ? text.length : end + 3;
      flush(start);
      out.push({ text: text.slice(start, index), hit: false, tone: "note" });
      plainAt = index;
      continue;
    }
    if (text[index] === "<" && isTagStart(text, index + 1)) {
      flush(index);
      index += 1;
      if (text[index] === "/") index += 1;
      let named = false;
      while (index < text.length && text[index] !== ">") {
        const ch = text[index];
        if (ch === '"' || ch === "'") {
          const start = index;
          index = consumeHtmlQuoted(text, index, ch);
          flush(start);
          out.push({ text: text.slice(start, index), hit: false, tone: "str" });
          plainAt = index;
          continue;
        }
        if (isTagNameChar(ch)) {
          const start = index;
          while (index < text.length && isTagNameChar(text[index])) index += 1;
          flush(start);
          out.push({ text: text.slice(start, index), hit: false, tone: named ? "attr" : "key" });
          named = true;
          plainAt = index;
          continue;
        }
        index += 1;
      }
      if (index < text.length && text[index] === ">") index += 1;
      continue;
    }
    index += 1;
  }
  flush(text.length);
  return out;
}

function consumeHtmlQuoted(text: string, index: number, quote: string): number {
  let cursor = index + 1;
  while (cursor < text.length) {
    if (text[cursor] === quote) return cursor + 1;
    cursor += 1;
  }
  return text.length;
}

function isTagStart(text: string, index: number): boolean {
  const ch = text[index] ?? "";
  if (ch === "/") return isTagNameChar(text[index + 1] ?? "");
  return isTagNameChar(ch) || ch === "!" || ch === "?";
}

function isTagNameChar(ch: string): boolean {
  return isIdent(ch) || ch === "-" || ch === ":";
}

function isHex(ch: string): boolean {
  return (ch >= "0" && ch <= "9") || (ch >= "a" && ch <= "f") || (ch >= "A" && ch <= "F");
}
