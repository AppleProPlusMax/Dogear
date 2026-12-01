<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, ref, watch } from "vue";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import markUrl from "../src-tauri/icons/128x128.png";
import { useSettingsStore } from "./stores/settings";
import { useI18n } from "./i18n";
import SettingsView from "./views/SettingsView.vue";
import WindowControls from "./components/WindowControls.vue";
import FirstRunGuide from "./components/FirstRunGuide.vue";
import ImageViewerModal from "./components/ImageViewerModal.vue";
import {
  layoutOffsets,
  revealScroll,
  searchText,
  visibleRange,
  ITEM_H,
  type SearchText,
} from "./listWindow";
import { paint, type Piece, type PaintMode } from "./richText";
import { clipMatches, parseSearch } from "./searchQuery";
import {
  armWindowDrag,
  clipImage,
  clipThumb,
  clipColors,
  copyClip,
  copyPlain,
  openLink,
  deleteClip,
  toggleClipPin,
  previewCode,
  type FoundColor,
  getEffectState,
  hidePanel,
  setImageViewer,
  setSearchNonempty,
  setSettingsOpen,
  listClips,
  startCapture,
  pasteClip,
  retryOcr,
  type Clip,
  type ClipsChanged,
  type OcrUpdate,
} from "./api";

type FilterId = "all" | "kept" | "text" | "link" | "image" | "code";

type CodeView = "pretty" | "compact" | "raw";

const codeModes = computed(() => [
  { id: "pretty" as const, label: t("pretty") },
  { id: "compact" as const, label: t("compact") },
  { id: "raw" as const, label: t("raw") },
]);

const filters = computed(() => [
  { id: "all" as const, label: t("kindAll") },
  { id: "text" as const, label: t("kindText") },
  { id: "link" as const, label: t("kindLink") },
  { id: "image" as const, label: t("kindImage") },
  { id: "code" as const, label: t("kindCode") },
  { id: "kept" as const, label: t("kindKept") },
]);

const settingsStore = useSettingsStore();
const { t, locale } = useI18n();

function togglePinned(event?: MouseEvent) {
  releaseMouseFocus(event);
  if (settingsStore.settings.autoHide) return;
  void settingsStore.update((cur) => ({ pinned: !cur.pinned })).catch(() => {});
}
const view = ref<"history" | "settings">("history");
const clips = ref<Clip[]>([]);
const query = ref("");
const filter = ref<FilterId>("all");
const selected = ref(0);
const imageOpen = ref(false);
let dismissGuard: { x: number; y: number; until: number } | null = null;
const notice = ref("");
let noticeTimer = 0;
let suppressNoticeClear = false;
let pasting = false;
let deleting = false;
let togglingPin = false;
let autoScrollSelected = false;

function showNotice(message: string) {
  notice.value = message;
  suppressNoticeClear = true;
  queueMicrotask(() => {
    suppressNoticeClear = false;
  });
  window.clearTimeout(noticeTimer);
  noticeTimer = window.setTimeout(() => {
    if (notice.value === message) notice.value = "";
  }, 1600);
}

function clearNotice() {
  suppressNoticeClear = false;
  window.clearTimeout(noticeTimer);
  notice.value = "";
}
const codeView = ref<CodeView>("pretty");
const shownCode = ref("");
const colors = ref<FoundColor[]>([]);
let previewToken = 0;
let colorToken = 0;
const searchEl = ref<HTMLInputElement | null>(null);
const panelEl = ref<HTMLElement | null>(null);
/// 图片以 data URL 取回，按条目做有界 LRU 缓存，避免持续浏览大图时内存无限增长。
const THUMB_CACHE_LIMIT = 150;
const FULL_IMAGE_CACHE_LIMIT = 12;
const THUMB_MAX_CONCURRENCY = 4;
const PREVIEW_CACHE_LIMIT = 64;
const COLOR_CACHE_LIMIT = 64;
const thumbs = ref<Record<number, string>>({});
const thumbOrder: number[] = [];
const thumbMiss = new Set<number>();
const thumbPending = new Map<number, number>();
let thumbDesired = new Set<number>();
let thumbQueue: number[] = [];
let thumbActive = 0;
let thumbTicket = 0;
const titleCache = new Map<number, string>();
const searchCache = new Map<number, { text: SearchText; content: string; ocr: string; source: string }>();
const codePreviewCache = new Map<string, string>();
const colorCache = new Map<number, { content: string; colors: FoundColor[] }>();
const pendingOcr = new Map<number, OcrUpdate>();
const PENDING_OCR_LIMIT = 64;
let historyReady = false;
let dirtyDuringInit = false;
const fullImages = ref<Record<number, string>>({});
const fullImageOrder: number[] = [];
const fullImagePending = new Set<number>();
let unlisten: UnlistenFn[] = [];
let disposed = false;

const languageNames: Record<string, string> = {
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

function kindLabel(clip: Clip) {
  if (clip.kind === "link") return t("kindLink");
  if (clip.kind === "image") return t("kindImage");
  if (clip.kind === "code") {
    const name = clip.language && clip.language !== "other" ? languageNames[clip.language] : "";
    return name || t("kindCode");
  }
  return t("kindText");
}

function imageSize(clip: Clip) {
  if (!clip.width || !clip.height) return t("kindImage");
  return `${clip.width} × ${clip.height}`;
}

/// 图片的副标题承担状态提示，所以识别中、失败这些都显示在这里。
function ocrLabel(clip: Clip) {
  if (clip.ocrStatus === "pending") return t("ocrPending");
  if (clip.ocrStatus === "failed") return t("ocrFailed");
  if (clip.ocrStatus === "empty") return t("ocrEmpty");
  if (clip.ocrStatus === "done") return t("ocrDone", { n: (clip.ocrText ?? "").length });
  return "";
}

function partClass(part: Piece) {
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

function titleParts(clip: Clip) {
  return paint(itemTitle(clip), "plain", parsedSearch.value.text);
}

function itemTitle(clip: Clip) {
  if (clip.kind === "image") return imageSize(clip);
  const cached = titleCache.get(clip.id);
  if (cached !== undefined) return cached;
  const line = firstLine(clip.content);
  titleCache.set(clip.id, line);
  return line;
}

/** 这些进程名是系统宿主，不是用户复制时所在的程序。旧记录里可能还存着它们。 */
function shownSource(clip: Clip) {
  const name = clip.sourceApp;
  if (!settingsStore.settings.showSource || !name) return "";
  const stem = name.toLowerCase();
  if (stem === "svchost.exe" || stem === "runtimebroker.exe" || stem === "dllhost.exe") return "";
  return name;
}

function itemSub(clip: Clip) {
  const body =
    clip.kind !== "image"
      ? t("itemMeta", { kind: kindLabel(clip), n: clip.content.length })
      : ocrLabel(clip)
        ? t("imageMeta", { status: ocrLabel(clip) })
        : t("kindImage");
  const source = shownSource(clip);
  return source ? `${source} · ${body}` : body;
}

function cachedSearchText(clip: Clip) {
  const ocr = clip.ocrText ?? "";
  const source = shownSource(clip);
  const found = searchCache.get(clip.id);
  if (found && found.content === clip.content && found.ocr === ocr && found.source === source) return found.text;
  const text = searchText(clip.content, ocr, source);
  searchCache.set(clip.id, { text, content: clip.content, ocr, source });
  return text;
}

function touchOrder(order: number[], id: number) {
  const index = order.indexOf(id);
  if (index >= 0) order.splice(index, 1);
  order.push(id);
}

function removeFromOrder(order: number[], id: number) {
  const index = order.indexOf(id);
  if (index >= 0) order.splice(index, 1);
}

function storeBoundedImage(
  store: Record<number, string>,
  order: number[],
  id: number,
  url: string,
  limit: number,
) {
  store[id] = url;
  touchOrder(order, id);
  while (order.length > limit) {
    const oldest = order.shift();
    if (oldest === undefined) break;
    if (oldest === current.value?.id && order.length > 0) {
      order.push(oldest);
      const nextOldest = order.shift();
      if (nextOldest !== undefined) delete store[nextOldest];
      continue;
    }
    delete store[oldest];
  }
}

function setLru<K, V>(map: Map<K, V>, key: K, value: V, limit: number) {
  if (map.has(key)) map.delete(key);
  map.set(key, value);
  if (map.size > limit) {
    const oldest = map.keys().next().value;
    if (oldest !== undefined) map.delete(oldest);
  }
}

function dropClipCache(id: number) {
  titleCache.delete(id);
  searchCache.delete(id);
  colorCache.delete(id);
  const prefix = `${id}:`;
  for (const key of codePreviewCache.keys()) {
    if (key.startsWith(prefix)) codePreviewCache.delete(key);
  }
  thumbMiss.delete(id);
  thumbPending.delete(id);
  fullImagePending.delete(id);
  pendingOcr.delete(id);
  removeFromOrder(thumbOrder, id);
  removeFromOrder(fullImageOrder, id);
  delete thumbs.value[id];
  delete fullImages.value[id];
}

const parsedSearch = computed(() => parseSearch(query.value));

const searched = computed(() => {
  const parsed = parsedSearch.value;
  if (!parsed.language && !parsed.ocrOnly && !parsed.pinnedOnly && !parsed.text) return clips.value;
  return clips.value.filter((clip) => clipMatches(clip, parsed, cachedSearchText(clip)));
});

const filterCounts = computed<Record<FilterId, number>>(() => {
  const counts: Record<FilterId, number> = {
    all: searched.value.length,
    text: 0,
    link: 0,
    image: 0,
    code: 0,
    kept: 0,
  };
  for (const clip of searched.value) {
    counts[clip.kind] += 1;
    if (clip.pinned) counts.kept += 1;
  }
  return counts;
});

const filtered = computed(() => {
  if (filter.value === "all") return searched.value;
  if (filter.value === "kept") return searched.value.filter((clip) => clip.pinned);
  return searched.value.filter((clip) => clip.kind === filter.value);
});

const current = computed(() => filtered.value[selected.value] ?? null);

const footerCountText = computed(() => {
  let kept = 0;
  for (const clip of clips.value) {
    if (clip.pinned) kept += 1;
  }
  const unpinned = clips.value.length - kept;
  const shortcut = settingsStore.settings.summonShortcut;
  const limit = settingsStore.settings.historyLimit;
  return kept > 0
    ? t("itemCountWithKept", { shortcut, n: unpinned, limit, kept })
    : t("itemCount", { shortcut, n: unpinned, limit });
});

const clockNow = ref(Date.now());
let clockTimer = 0;
const todayKey = computed(() => dayKey(clockNow.value));

const groups = computed(() => {
  // 仅在跨天或切换语言时重算分组，避免 60s 相对时间定时器每分钟重建整个虚拟列表。
  void locale.value;
  const [year, month, day] = todayKey.value.split("-").map(Number);
  const now = new Date(year, month - 1, day);
  const buckets = new Map<string, { label: string; items: { clip: Clip; index: number }[] }>();
  filtered.value.forEach((clip, index) => {
    const key = dayKey(clip.createdAt);
    const existing = buckets.get(key);
    if (existing) {
      existing.items.push({ clip, index });
    } else {
      buckets.set(key, {
        label: dayLabel(clip.createdAt, now),
        items: [{ clip, index }],
      });
    }
  });
  return [...buckets.entries()];
});

type FlatRow =
  | { type: "group"; key: string; label: string }
  | { type: "item"; key: string; index: number; clip: Clip };

const listEl = ref<HTMLElement | null>(null);
const scrollTop = ref(0);
const listHeight = ref(640);
let anchorId = 0;
let anchorDelta = 0;
let scrollRaf = 0;
let pendingScrollEl: HTMLElement | null = null;

const flatRows = computed(() => {
  const out: FlatRow[] = [];
  for (const [key, group] of groups.value) {
    out.push({ type: "group", key: `g:${key}`, label: group.label });
    for (const item of group.items) out.push({ type: "item", key: `i:${item.clip.id}`, index: item.index, clip: item.clip });
  }
  return out;
});

const rowKinds = computed(() => flatRows.value.map((row) => row.type));
const rowLayout = computed(() => layoutOffsets(rowKinds.value));

let lastWindow: {
  source: FlatRow[];
  start: number;
  end: number;
  offset: number;
  total: number;
  result: { rows: FlatRow[]; offset: number; total: number };
} | null = null;

const windowed = computed(() => {
  const rows = flatRows.value;
  const layout = rowLayout.value;
  const maxScroll = Math.max(0, layout.total - listHeight.value);
  const top = Math.min(scrollTop.value, maxScroll);
  const range = visibleRange(layout.offsets, rowKinds.value, top, listHeight.value);
  const offset = layout.offsets[range.start] ?? 0;
  if (
    lastWindow &&
    lastWindow.source === rows &&
    lastWindow.start === range.start &&
    lastWindow.end === range.end &&
    lastWindow.offset === offset &&
    lastWindow.total === layout.total
  ) {
    return lastWindow.result;
  }
  const result = {
    rows: rows.slice(range.start, range.end),
    offset,
    total: layout.total,
  };
  lastWindow = {
    source: rows,
    start: range.start,
    end: range.end,
    offset,
    total: layout.total,
    result,
  };
  return result;
});

function captureAnchor() {
  const el = listEl.value;
  if (!el || el.scrollTop <= 0) {
    anchorId = 0;
    return;
  }
  const layout = rowLayout.value;
  const rows = flatRows.value;
  const range = visibleRange(layout.offsets, rowKinds.value, el.scrollTop, el.clientHeight, 0);
  for (let index = range.start; index < rows.length; index++) {
    const row = rows[index];
    if (row.type !== "item") continue;
    anchorId = row.clip.id;
    anchorDelta = el.scrollTop - layout.offsets[index];
    return;
  }
  anchorId = 0;
}

function restoreAnchor() {
  const el = listEl.value;
  if (!el || !anchorId) return;
  const index = flatRows.value.findIndex((row) => row.type === "item" && row.clip.id === anchorId);
  if (index < 0) return;
  const next = Math.max(0, rowLayout.value.offsets[index] + anchorDelta);
  if (Math.abs(next - el.scrollTop) < 1) return;
  el.scrollTop = next;
  scrollTop.value = el.scrollTop;
}

function scrollSelectedIntoView() {
  const el = listEl.value;
  if (!el) return;
  const index = flatRows.value.findIndex((row) => row.type === "item" && row.index === selected.value);
  if (index < 0) return;
  let itemTop = rowLayout.value.offsets[index];
  let itemHeight = ITEM_H;
  if (selected.value === 0) {
    itemTop = 0;
  } else if (index > 0 && flatRows.value[index - 1].type === "group" && itemTop < el.scrollTop) {
    itemTop = rowLayout.value.offsets[index - 1];
    itemHeight = ITEM_H + (rowLayout.value.offsets[index] - itemTop);
  }
  const next = revealScroll(itemTop, itemHeight, el.scrollTop, el.clientHeight);
  if (next !== el.scrollTop) {
    el.scrollTop = next;
    scrollTop.value = next;
  }
  captureAnchor();
}

function cancelPendingScroll() {
  if (scrollRaf) {
    window.cancelAnimationFrame(scrollRaf);
    scrollRaf = 0;
  }
  pendingScrollEl = null;
}

function flushListScroll() {
  scrollRaf = 0;
  const el = pendingScrollEl;
  pendingScrollEl = null;
  if (!el) return;
  scrollTop.value = el.scrollTop;
  captureAnchor();
}

function onListScroll(event: Event) {
  const el = event.target;
  if (!(el instanceof HTMLElement)) return;
  pendingScrollEl = el;
  if (!scrollRaf) {
    scrollRaf = window.requestAnimationFrame(flushListScroll);
  }
}

watch(listEl, (el, _, onCleanup) => {
  cancelPendingScroll();
  if (!el) {
    scrollTop.value = 0;
    anchorId = 0;
    return;
  }
  scrollTop.value = el.scrollTop;
  const observer = new ResizeObserver(() => {
    listHeight.value = el.clientHeight;
  });
  observer.observe(el);
  listHeight.value = el.clientHeight;
  if (selected.value > 0) {
    nextTick(() => scrollSelectedIntoView());
  }
  onCleanup(() => observer.disconnect());
});

watch(flatRows, () => {
  nextTick(() => restoreAnchor());
});

watch([query, filter], () => {
  cancelPendingScroll();
  anchorId = 0;
  scrollTop.value = 0;
  if (listEl.value) listEl.value.scrollTop = 0;
});

watch(
  () => settingsStore.settings.showSource,
  () => searchCache.clear(),
);

watch(
  () => {
    const visible = windowed.value.rows
      .flatMap((row) => (row.type === "item" && row.clip.kind === "image" ? [row.clip.id] : []))
      .join(",");
    const selectedId = current.value?.kind === "image" ? current.value.id : "";
    return `${visible}|${selectedId}`;
  },
  () => {
    void loadVisibleThumbs();
  },
);

function restoreSelection(activeId: number | null) {
  if (activeId !== null) {
    const index = filtered.value.findIndex((clip) => clip.id === activeId);
    if (index >= 0) {
      selected.value = index;
      return;
    }
  }
  if (selected.value >= filtered.value.length) {
    selected.value = Math.max(0, filtered.value.length - 1);
  }
}

async function refresh() {
  const activeId = current.value?.id ?? null;
  searchCache.clear();
  const next = await listClips();
  const validIds = new Set(next.map((clip) => clip.id));
  for (const key of Object.keys(thumbs.value)) {
    const id = Number(key);
    if (!validIds.has(id)) dropClipCache(id);
  }
  for (const key of Object.keys(fullImages.value)) {
    const id = Number(key);
    if (!validIds.has(id)) dropClipCache(id);
  }
  for (const id of [...titleCache.keys()]) {
    if (!validIds.has(id)) titleCache.delete(id);
  }
  for (const id of [...colorCache.keys()]) {
    if (!validIds.has(id)) colorCache.delete(id);
  }
  for (const key of [...codePreviewCache.keys()]) {
    const id = Number(key.slice(0, key.indexOf(":")));
    if (!validIds.has(id)) codePreviewCache.delete(key);
  }
  for (const id of [...thumbMiss]) {
    if (!validIds.has(id)) thumbMiss.delete(id);
  }
  clips.value = next;
  restoreSelection(activeId);
  void loadFullImage();
}

function applySteps(steps: ClipsChanged["steps"]) {
  if (steps.length === 0) return;
  const activeId = current.value?.id ?? null;
  const next = clips.value.slice();
  for (const step of steps) {
    for (const id of step.removedIds) {
      const index = next.findIndex((clip) => clip.id === id);
      if (index >= 0) next.splice(index, 1);
      dropClipCache(id);
    }
    const index = next.findIndex((clip) => clip.id === step.clip.id);
    if (index >= 0) next.splice(index, 1);
    const earlier = pendingOcr.get(step.clip.id);
    if (earlier) {
      step.clip.ocrStatus = earlier.ocrStatus;
      step.clip.ocrText = earlier.ocrText;
      step.clip.ocrLang = earlier.ocrLang;
      pendingOcr.delete(step.clip.id);
    }
    searchCache.delete(step.clip.id);
    thumbMiss.delete(step.clip.id);
    next.unshift(step.clip);
    if (step.clip.kind !== "image") titleCache.set(step.clip.id, firstLine(step.clip.content));
  }
  clips.value = next;
  restoreSelection(activeId);
  void loadFullImage();
}

function applyPruned(removedIds: number[]) {
  const gone = new Set(removedIds);
  if (!gone.size) return;
  const activeId = current.value?.id ?? null;
  clips.value = clips.value.filter((clip) => !gone.has(clip.id));
  for (const id of gone) dropClipCache(id);
  restoreSelection(activeId);
}

function onClipsChanged(payload: ClipsChanged) {
  if (!historyReady) {
    dirtyDuringInit = true;
    return;
  }
  applySteps(payload.steps);
}

function applyOcr(update: OcrUpdate) {
  searchCache.delete(update.id);
  const clip = clips.value.find((item) => item.id === update.id);
  if (!clip) return false;
  const activeId = current.value?.id ?? null;
  clip.ocrStatus = update.ocrStatus;
  clip.ocrText = update.ocrText;
  clip.ocrLang = update.ocrLang;
  pendingOcr.delete(update.id);
  restoreSelection(activeId);
  return true;
}

function onOcrUpdated(update: OcrUpdate) {
  if (!historyReady) {
    dirtyDuringInit = true;
    return;
  }
  if (!applyOcr(update)) {
    if (pendingOcr.size >= PENDING_OCR_LIMIT && !pendingOcr.has(update.id)) {
      const oldest = pendingOcr.keys().next().value;
      if (oldest !== undefined) pendingOcr.delete(oldest);
    }
    pendingOcr.set(update.id, update);
  }
}

function loadVisibleThumbs() {
  const nextDesired = new Set<number>();
  const nextQueue: number[] = [];
  const selectedClip = current.value;
  if (selectedClip?.kind === "image") {
    nextDesired.add(selectedClip.id);
    if (
      !thumbs.value[selectedClip.id] &&
      !thumbMiss.has(selectedClip.id) &&
      !thumbPending.has(selectedClip.id)
    ) {
      nextQueue.push(selectedClip.id);
    }
  }
  for (const row of windowed.value.rows) {
    if (row.type !== "item" || row.clip.kind !== "image") continue;
    const id = row.clip.id;
    if (nextDesired.has(id)) continue;
    nextDesired.add(id);
    if (!thumbs.value[id] && !thumbMiss.has(id) && !thumbPending.has(id)) {
      nextQueue.push(id);
    }
  }
  thumbDesired = nextDesired;
  thumbQueue = nextQueue;
  pumpThumbPool();
}

function pumpThumbPool() {
  while (!disposed && thumbActive < THUMB_MAX_CONCURRENCY && thumbQueue.length > 0) {
    const id = thumbQueue.shift()!;
    if (!thumbDesired.has(id) || thumbs.value[id] || thumbMiss.has(id) || thumbPending.has(id)) {
      continue;
    }
    const ticket = ++thumbTicket;
    thumbPending.set(id, ticket);
    thumbActive += 1;
    void clipThumb(id)
      .then((url) => {
        if (disposed || thumbPending.get(id) !== ticket) return;
        if (!clips.value.some((item) => item.id === id)) return;
        storeBoundedImage(thumbs.value, thumbOrder, id, url, THUMB_CACHE_LIMIT);
      })
      .catch(() => {
        if (!disposed && thumbPending.get(id) === ticket) thumbMiss.add(id);
      })
      .finally(() => {
        if (thumbPending.get(id) === ticket) thumbPending.delete(id);
        thumbActive -= 1;
        if (!disposed) pumpThumbPool();
      });
  }
}

async function loadFullImage() {
  const clip = current.value;
  if (!clip || clip.kind !== "image") return;
  const id = clip.id;
  if (fullImages.value[id]) {
    touchOrder(fullImageOrder, id);
    return;
  }
  if (fullImagePending.has(id)) return;
  fullImagePending.add(id);
  try {
    const url = await clipImage(id);
    if (disposed || current.value?.id !== id) return;
    storeBoundedImage(fullImages.value, fullImageOrder, id, url, FULL_IMAGE_CACHE_LIMIT);
  } catch (err) {
    if (!disposed && current.value?.id === id) {
      showNotice(err instanceof Error ? err.message : String(err));
    }
  } finally {
    fullImagePending.delete(id);
  }
}

const currentImage = computed(() => {
  const clip = current.value;
  if (!clip || clip.kind !== "image") return "";
  return fullImages.value[clip.id] ?? thumbs.value[clip.id] ?? "";
});

const currentText = computed(() => {
  const clip = current.value;
  if (!clip) return "";
  return clip.kind === "image" ? clip.ocrText ?? "" : clip.content;
});

const displayContent = computed(() => {
  const clip = current.value;
  if (!clip) return "";
  if (clip.kind === "code" && codeView.value !== "raw") return shownCode.value || clip.content;
  return clip.content;
});

const previewParts = computed(() => {
  const clip = current.value;
  if (!clip) return [];
  const text = clip.kind === "image" ? currentText.value : displayContent.value;
  const mode: PaintMode =
    clip.kind !== "image" &&
    (clip.language === "json" ||
      clip.language === "sql" ||
      clip.language === "js" ||
      clip.language === "ts" ||
      clip.language === "java" ||
      clip.language === "python" ||
      clip.language === "html" ||
      clip.language === "css" ||
      clip.language === "c" ||
      clip.language === "cpp")
      ? clip.language
      : "plain";
  return paint(text, mode, parsedSearch.value.text);
});

function clipView(clip: Clip | undefined) {
  return clip?.kind === "code" ? codeView.value : "raw";
}

function focusSearch() {
  if (settingsStore.guideOpen || view.value !== "history") return;
  nextTick(() => {
    if (settingsStore.guideOpen || view.value !== "history") return;
    searchEl.value?.focus();
  });
}

function releaseMouseFocus(event?: MouseEvent) {
  if (event && event.detail > 0) focusPanel();
}

function restorePanelFocusIfLost() {
  nextTick(() => {
    if (view.value !== "history" || settingsStore.guideOpen) return;
    const active = document.activeElement;
    if (!active || active === document.body || active === document.documentElement) {
      focusPanel();
    }
  });
}

async function pasteSelected(asText = false, event?: MouseEvent) {
  releaseMouseFocus(event);
  const clip = current.value;
  if (!clip || pasting) return;
  pasting = true;
  clearNotice();
  try {
    await pasteClip(clip.id, asText, clipView(clip));
  } catch (err) {
    showNotice(err instanceof Error ? err.message : String(err));
  } finally {
    pasting = false;
  }
}

async function openSelected(event?: MouseEvent) {
  releaseMouseFocus(event);
  const clip = current.value;
  if (!clip || clip.kind !== "link") return;
  clearNotice();
  try {
    await openLink(clip.id);
    showNotice(t("openedBrowser"));
  } catch (err) {
    showNotice(err instanceof Error ? err.message : String(err));
  }
}

async function copySelected(asText = false, event?: MouseEvent) {
  releaseMouseFocus(event);
  const clip = current.value;
  if (!clip) return;
  clearNotice();
  try {
    await copyClip(clip.id, asText, clipView(clip));
    showNotice(asText ? t("copiedText") : t("copied"));
  } catch (err) {
    showNotice(err instanceof Error ? err.message : String(err));
  }
}

async function toggleFavorite(event?: MouseEvent) {
  releaseMouseFocus(event);
  const clip = current.value;
  if (!clip || togglingPin) return;
  togglingPin = true;
  const id = clip.id;
  try {
    const pinned = await toggleClipPin(id);
    const target = clips.value.find((item) => item.id === id);
    if (target) target.pinned = pinned;
    if (selected.value >= filtered.value.length) {
      selectAndReveal(Math.max(0, filtered.value.length - 1));
    }
    restorePanelFocusIfLost();
  } catch (err) {
    showNotice(err instanceof Error ? err.message : String(err));
  } finally {
    togglingPin = false;
  }
}

async function deleteSelected(event?: MouseEvent) {
  releaseMouseFocus(event);
  const clip = current.value;
  if (!clip || deleting) return;
  deleting = true;
  const id = clip.id;
  clearNotice();
  try {
    await deleteClip(id);
    const index = clips.value.findIndex((item) => item.id === id);
    if (index >= 0) clips.value.splice(index, 1);
    dropClipCache(id);
    if (selected.value >= filtered.value.length) {
      selectAndReveal(Math.max(0, filtered.value.length - 1));
    }
    showNotice(t("removedItem"));
    restorePanelFocusIfLost();
  } catch (err) {
    showNotice(err instanceof Error ? err.message : String(err));
  } finally {
    deleting = false;
  }
}

async function recognizeSelected(event?: MouseEvent) {
  releaseMouseFocus(event);
  const clip = current.value;
  if (!clip || clip.kind !== "image" || clip.ocrStatus === "pending") return;
  clearNotice();
  const id = clip.id;
  const previousStatus = clip.ocrStatus;
  const previousText = clip.ocrText;
  const previousLang = clip.ocrLang;
  try {
    clip.ocrStatus = "pending";
    clip.ocrText = null;
    clip.ocrLang = null;
    searchCache.delete(id);
    if (selected.value >= filtered.value.length) {
      selectAndReveal(Math.max(0, filtered.value.length - 1));
    }
    restorePanelFocusIfLost();
    await retryOcr(id).catch((err) => {
      const target = clips.value.find((item) => item.id === id);
      if (target) {
        target.ocrStatus = previousStatus;
        target.ocrText = previousText;
        target.ocrLang = previousLang;
        searchCache.delete(id);
      }
      throw err;
    });
  } catch (err) {
    showNotice(err instanceof Error ? err.message : String(err));
  }
}

function syncImageViewerFlag(open: boolean) {
  if (!("__TAURI_INTERNALS__" in window)) return;
  void setImageViewer(open).catch(() => {});
}

function openImage() {
  if (settingsStore.guideOpen) return;
  if (current.value?.kind !== "image" || !currentImage.value) return;
  imageOpen.value = true;
  syncImageViewerFlag(true);
  void loadFullImage();
}

function closeImage(event?: Event) {
  if (!imageOpen.value) return;
  if (event instanceof MouseEvent) {
    dismissGuard = { x: event.clientX, y: event.clientY, until: performance.now() + 500 };
  }
  imageOpen.value = false;
  syncImageViewerFlag(false);
  nextTick(() => {
    if (view.value === "history" && !settingsStore.guideOpen) focusPanel();
  });
}

watch(
  () => imageOpen.value && (!current.value || current.value.kind !== "image" || !currentImage.value),
  (invalid) => {
    if (invalid) closeImage();
  },
);

function swallowDismissFollowup(event: Event) {
  if (!dismissGuard || performance.now() > dismissGuard.until) {
    dismissGuard = null;
    return;
  }
  if (!(event instanceof MouseEvent)) return;
  const dx = event.clientX - dismissGuard.x;
  const dy = event.clientY - dismissGuard.y;
  if (dx * dx + dy * dy > 64) return;
  event.preventDefault();
  event.stopPropagation();
}

function focusPanel() { panelEl.value?.focus({ preventScroll: true }); }
function selectCodeView(mode: CodeView) {
  codeView.value = mode;
  focusPanel();
}

function selectAndReveal(index: number) {
  if (selected.value === index) {
    nextTick(() => scrollSelectedIntoView());
    return;
  }
  autoScrollSelected = true;
  selected.value = index;
}

function selectFilter(id: FilterId) { filter.value = id; selected.value = 0; focusPanel(); }
function selectItem(index: number) { selectAndReveal(index); focusPanel(); }
function cycleFilter(backward: boolean) {
  if (document.activeElement !== searchEl.value) focusPanel();
  const ids = filters.value.map((item) => item.id);
  const index = Math.max(0, ids.indexOf(filter.value));
  const step = backward ? -1 : 1;
  filter.value = ids[(index + step + ids.length) % ids.length];
  selected.value = 0;
}

function focusedActionButton(event: KeyboardEvent) {
  const target = event.target;
  if (!(target instanceof HTMLElement)) return false;
  const interactive = target.closest("button, a, select, textarea");
  if (!interactive) return false;
  return !interactive.classList.contains("item");
}

function onKeydown(event: KeyboardEvent) {
  if (view.value !== "history" || settingsStore.guideOpen) return;
  if (imageOpen.value) {
    if (event.key === "Escape" || event.code === "Escape") {
      event.preventDefault();
      closeImage();
      return;
    }
    const target = event.target;
    if (target instanceof HTMLElement && target.closest(".viewer-x") && (event.key === "Enter" || event.key === " ")) {
      return;
    }
    event.preventDefault();
    return;
  }
  if (event.isComposing || event.keyCode === 229) return;
  if (event.key === "Tab" && !event.ctrlKey && !event.altKey && !event.metaKey && !settingsStore.guideOpen) {
    event.preventDefault();
    cycleFilter(event.shiftKey);
    return;
  }
  if (event.key === "ArrowDown") {
    if (document.activeElement !== searchEl.value) focusPanel();
    event.preventDefault();
    if (filtered.value.length === 0) return;
    selectAndReveal((selected.value + 1) % filtered.value.length);
  } else if (event.key === "ArrowUp") {
    if (document.activeElement !== searchEl.value) focusPanel();
    event.preventDefault();
    if (filtered.value.length === 0) return;
    selectAndReveal((selected.value - 1 + filtered.value.length) % filtered.value.length);
  } else if (event.key === "Enter" && !focusedActionButton(event)) {
    event.preventDefault();
    void pasteSelected(event.shiftKey);
  } else if (event.key.toLowerCase() === "o" && event.ctrlKey && !event.altKey && !event.shiftKey) {
    event.preventDefault();
    void recognizeSelected();
  } else if (event.key.toLowerCase() === "p" && (event.ctrlKey || event.metaKey) && !event.altKey && !event.shiftKey) {
    event.preventDefault();
    void toggleFavorite();
  } else if (event.key === "Delete" && !event.repeat && !editingText(event)) {
    event.preventDefault();
    void deleteSelected();
  }
}

function editingText(event: KeyboardEvent) {
  const target = event.target;
  return target instanceof HTMLInputElement || target instanceof HTMLTextAreaElement;
}

function captureScreen(event?: MouseEvent) {
  releaseMouseFocus(event);
  void startCapture().catch((err) => {
    showNotice(err instanceof Error ? err.message : String(err));
  });
}

function openSettingsView() {
  closeImage();
  if (settingsStore.guideOpen) void settingsStore.finishGuide();
  view.value = "settings";
}

function showHistory() {
  closeImage();
  view.value = "history";
  focusSearch();
}

watch(() => settingsStore.guideOpen, (open) => {
  if (open) {
    closeImage();
    view.value = "history";
  } else focusSearch();
});

watch(
  () => current.value?.id,
  () => {
    closeImage();
  },
);

function onEscape(event: KeyboardEvent) {
  if (imageOpen.value && (event.key === "Escape" || event.code === "Escape")) {
    event.preventDefault();
    event.stopPropagation();
    closeImage();
    return;
  }
  if (event.isComposing || event.keyCode === 229) return;
  if (event.key !== "Escape") return;
  if (settingsStore.capturing || settingsStore.guideOpen) return;
  if (view.value === "settings") {
    event.preventDefault();
    event.stopPropagation();
    showHistory();
    return;
  }
  if (view.value === "history" && query.value.length > 0) {
    event.preventDefault();
    event.stopPropagation();
    query.value = "";
    selected.value = 0;
    return;
  }
  if (!("__TAURI_INTERNALS__" in window)) return;
  event.preventDefault();
  event.stopPropagation();
  void hidePanel();
}

function dragWouldStart(event: MouseEvent) {
  if (event.button !== 0 || event.detail > 2) return false;
  const path = event.composedPath();
  for (const node of path) {
    if (!(node instanceof HTMLElement)) continue;
    const attr = node.getAttribute("data-tauri-drag-region");
    const blocksDrag =
      node.matches("input, button, a, select, textarea, label, summary")
      || node.getAttribute("role") === "tab";
    if (blocksDrag && attr === null) return false;
    if (attr === null) continue;
    if (attr === "false") return false;
    if (attr === "deep") return true;
    return node === path[0];
  }
  return false;
}

function onDragPointerDown(event: MouseEvent) {
  if (!dragWouldStart(event)) return;
  void armWindowDrag();
}

function firstLine(content: string) {
  let start = 0;
  while (start < content.length) {
    const code = content.charCodeAt(start);
    if (code !== 32 && code !== 9 && code !== 10 && code !== 13) break;
    start++;
  }
  if (start >= content.length) return "";
  let end = start;
  const limit = Math.min(content.length, start + 200);
  while (end < limit) {
    const code = content.charCodeAt(end);
    if (code === 10 || code === 13) break;
    end++;
  }
  return content.slice(start, end).trim();
}

function dayKey(createdAt: number) {
  const date = new Date(createdAt);
  return `${date.getFullYear()}-${date.getMonth() + 1}-${date.getDate()}`;
}

function dayLabel(createdAt: number, now = new Date(clockNow.value)) {
  const date = new Date(createdAt);
  const utcDay = (value: Date) => Date.UTC(value.getFullYear(), value.getMonth(), value.getDate());
  const diffDays = Math.round((utcDay(now) - utcDay(date)) / 86_400_000);
  if (diffDays <= 0) return t("today");
  if (diffDays === 1) return t("yesterday");
  const sameYear = date.getFullYear() === now.getFullYear();
  if (locale.value === "en") {
    return date.toLocaleDateString("en", sameYear ? { month: "short", day: "numeric" } : { year: "numeric", month: "short", day: "numeric" });
  }
  const md = t("monthDay", { m: date.getMonth() + 1, d: date.getDate() });
  return sameYear ? md : `${date.getFullYear()}年${md}`;
}

function relativeTime(createdAt: number) {
  const nowMs = clockNow.value;
  const delta = Math.max(0, nowMs - createdAt);
  const minutes = Math.floor(delta / 60000);
  if (minutes < 1) return t("justNow");
  if (minutes < 60) return t("minutesAgo", { n: minutes });
  const hours = Math.floor(minutes / 60);
  if (hours < 24) return t("hoursAgo", { n: hours });
  return dayLabel(createdAt, new Date(nowMs));
}

function lineCount(content: string) {
  let count = 1;
  for (let index = 0; index < content.length; index++) {
    const code = content.charCodeAt(index);
    if (code === 10) count++;
    else if (code === 13) {
      count++;
      if (content.charCodeAt(index + 1) === 10) index++;
    }
  }
  return count;
}

const displayLineCount = computed(() => lineCount(displayContent.value));

watch(
  [() => current.value?.id, () => current.value?.content, codeView],
  async () => {
    const clip = current.value;
    const token = ++previewToken;
    if (!clip || clip.kind !== "code" || codeView.value === "raw") {
      shownCode.value = clip?.kind === "code" ? clip.content : "";
      return;
    }
    const cacheKey = `${clip.id}:${codeView.value}:${clip.content.length}`;
    const cached = codePreviewCache.get(cacheKey);
    if (cached !== undefined) {
      setLru(codePreviewCache, cacheKey, cached, PREVIEW_CACHE_LIMIT);
      shownCode.value = cached;
      return;
    }
    shownCode.value = "";
    try {
      const text = await previewCode(clip.id, codeView.value);
      setLru(codePreviewCache, cacheKey, text, PREVIEW_CACHE_LIMIT);
      if (token === previewToken) shownCode.value = text;
    } catch {
      if (token === previewToken) shownCode.value = clip.content;
    }
  },
);

watch(
  [() => current.value?.id, () => current.value?.kind, () => current.value?.content],
  async () => {
    const clip = current.value;
    const token = ++colorToken;
    colors.value = [];
    if (!clip || (clip.kind !== "text" && clip.kind !== "code")) {
      return;
    }
    const cached = colorCache.get(clip.id);
    if (cached && cached.content === clip.content) {
      setLru(colorCache, clip.id, cached, COLOR_CACHE_LIMIT);
      colors.value = cached.colors;
      return;
    }
    try {
      const found = await clipColors(clip.id);
      setLru(colorCache, clip.id, { content: clip.content, colors: found }, COLOR_CACHE_LIMIT);
      if (token === colorToken) colors.value = found;
    } catch {
      if (token === colorToken) colors.value = [];
    }
  },
);

async function copyColor(rgb: string, event?: MouseEvent) {
  releaseMouseFocus(event);
  clearNotice();
  try {
    await copyPlain(rgb);
    showNotice(t("copiedRgb"));
  } catch (err) {
    showNotice(err instanceof Error ? err.message : String(err));
  }
}

watch(query, (value) => {
  if (view.value !== "history" || !("__TAURI_INTERNALS__" in window)) return;
  void setSearchNonempty(value.length > 0).catch(() => {});
});

watch(view, (next) => {
  if (!("__TAURI_INTERNALS__" in window)) return;
  void setSettingsOpen(next === "settings").catch(() => {});
  void setSearchNonempty(next === "history" && query.value.length > 0).catch(() => {});
});

watch(
  () => current.value?.id ?? null,
  () => {
    if (!suppressNoticeClear) clearNotice();
    void loadFullImage();
  },
);

watch(selected, () => {
  if (!autoScrollSelected) return;
  autoScrollSelected = false;
  nextTick(() => scrollSelectedIntoView());
});

async function registerListener(promise: Promise<UnlistenFn>) {
  const stop = await promise;
  if (disposed) {
    stop();
    return;
  }
  unlisten.push(stop);
}

function startClock() {
  if (clockTimer) return;
  clockNow.value = Date.now();
  clockTimer = window.setInterval(() => {
    clockNow.value = Date.now();
  }, 60_000);
}

function stopClock() {
  if (!clockTimer) return;
  window.clearInterval(clockTimer);
  clockTimer = 0;
}

function clearFullImageCache() {
  if (fullImageOrder.length === 0) return;
  fullImages.value = {};
  fullImageOrder.length = 0;
}

function onVisibilityChange() {
  if (document.hidden) {
    stopClock();
    if (!imageOpen.value) clearFullImageCache();
  } else {
    startClock();
    void loadFullImage();
  }
}

onMounted(async () => {
  disposed = false;
  if (!document.hidden) startClock();
  document.addEventListener("visibilitychange", onVisibilityChange);
  window.addEventListener("keydown", onEscape, true);
  window.addEventListener("keydown", onKeydown);
  window.addEventListener("pointerdown", swallowDismissFollowup, true);
  window.addEventListener("click", swallowDismissFollowup, true);
  if (!("__TAURI_INTERNALS__" in window)) return;
  window.addEventListener("mousedown", onDragPointerDown, true);
  try {
    await Promise.all([
      registerListener(
        listen<{ removedIds: number[] }>("history-pruned", (event) => {
          if (!historyReady) {
            dirtyDuringInit = true;
            return;
          }
          applyPruned(event.payload.removedIds);
        }),
      ),
      registerListener(
        listen<ClipsChanged>("clips-changed", (event) => {
          onClipsChanged(event.payload);
        }),
      ),
      registerListener(
        listen<OcrUpdate>("ocr-updated", (event) => {
          onOcrUpdated(event.payload);
        }),
      ),
      registerListener(
        listen("window-shown", () => {
          startClock();
          clockNow.value = Date.now();
          closeImage();
          view.value = "history";
          query.value = "";
          filter.value = "all";
          selected.value = 0;
          anchorId = 0;
          scrollTop.value = 0;
          if (listEl.value) listEl.value.scrollTop = 0;
          clearNotice();
          void loadFullImage();
          focusSearch();
        }),
      ),
      registerListener(
        listen("open-settings", () => {
          openSettingsView();
        }),
      ),
      registerListener(
        listen("close-settings", () => {
          if (view.value === "settings") showHistory();
        }),
      ),
      registerListener(
        listen("close-guide", () => {
          if (settingsStore.guideOpen) void settingsStore.finishGuide();
        }),
      ),
      registerListener(
        listen("close-image-viewer", () => {
          closeImage();
        }),
      ),
      registerListener(
        listen("clear-search", () => {
          query.value = "";
          selected.value = 0;
        }),
      ),
      registerListener(
        listen<{ effect: string }>("effect-changed", (event) => {
          document.documentElement.dataset.effect = event.payload.effect;
        }),
      ),
    ]);
  } catch (err) {
    showNotice(err instanceof Error ? err.message : String(err));
  }
  const effectTask = getEffectState()
    .then((effect) => {
      document.documentElement.dataset.effect = effect.effect;
    })
    .catch(() => {});
  try {
    let initPasses = 0;
    do {
      dirtyDuringInit = false;
      initPasses += 1;
      try {
        await refresh();
      } catch (err) {
        showNotice(err instanceof Error ? err.message : String(err));
        break;
      }
    } while (dirtyDuringInit && initPasses < 3 && !disposed);
    await effectTask;
  } finally {
    historyReady = true;
    focusSearch();
  }
});

onUnmounted(() => {
  disposed = true;
  cancelPendingScroll();
  stopClock();
  window.clearTimeout(noticeTimer);
  document.removeEventListener("visibilitychange", onVisibilityChange);
  window.removeEventListener("keydown", onEscape, true);
  window.removeEventListener("keydown", onKeydown);
  window.removeEventListener("pointerdown", swallowDismissFollowup, true);
  window.removeEventListener("click", swallowDismissFollowup, true);
  window.removeEventListener("mousedown", onDragPointerDown, true);
  for (const stop of unlisten) stop();
  unlisten = [];
});
</script>

<template>
  <SettingsView v-if="view === 'settings'" @back="showHistory" />
  <main v-else ref="panelEl" class="panel" tabindex="-1">
    <header class="top" data-tauri-drag-region>
      <div class="brand" data-tauri-drag-region>
        <img :src="markUrl" alt="" />
        <span>Dogear</span>
        <span class="actions">
          <button
            v-if="!settingsStore.settings.autoHide"
            type="button"
            class="gear"
            :class="{ on: settingsStore.settings.pinned }"
            :aria-pressed="settingsStore.settings.pinned"
            :aria-label="settingsStore.settings.pinned ? t('unpin') : t('pin')"
            @click="togglePinned($event)"
          >
            <svg viewBox="0 0 24 24" aria-hidden="true">
              <path d="M12 17v5" />
              <path d="M9 10.76a2 2 0 0 1-1.11 1.79l-1.78.9A2 2 0 0 0 5 15.24V16a1 1 0 0 0 1 1h12a1 1 0 0 0 1-1v-.76a2 2 0 0 0-1.11-1.79l-1.78-.9A2 2 0 0 1 15 10.76V7a1 1 0 0 1 1-1 2 2 0 0 0 0-4H8a2 2 0 0 0 0 4 1 1 0 0 1 1 1z" />
            </svg>
          </button>
          <button
            type="button"
            class="gear"
            :aria-label="t('screenshot')"
            :title="`${t('screenshot')} ${settingsStore.settings.captureShortcut}`"
            @click="captureScreen($event)"
          >
            <svg viewBox="0 0 24 24" aria-hidden="true">
              <path d="M7 3H5a2 2 0 0 0-2 2v2M17 3h2a2 2 0 0 1 2 2v2M21 17v2a2 2 0 0 1-2 2h-2M7 21H5a2 2 0 0 1-2-2v-2" />
              <circle cx="12" cy="12" r="3.2" />
            </svg>
          </button>
          <button type="button" class="gear" :aria-label="t('settingsTitle')" @click="openSettingsView()">
            <svg viewBox="0 0 24 24" aria-hidden="true">
              <circle cx="12" cy="12" r="3" />
              <path d="M12.22 2h-.44a2 2 0 0 0-2 2v.18a2 2 0 0 1-1 1.73l-.43.25a2 2 0 0 1-2 0l-.15-.08a2 2 0 0 0-2.73.73l-.22.38a2 2 0 0 0 .73 2.73l.15.1a2 2 0 0 1 1 1.72v.51a2 2 0 0 1-1 1.74l-.15.09a2 2 0 0 0-.73 2.73l.22.38a2 2 0 0 0 2.73.73l.15-.08a2 2 0 0 1 2 0l.43.25a2 2 0 0 1 1 1.73V20a2 2 0 0 0 2 2h.44a2 2 0 0 0 2-2v-.18a2 2 0 0 1 1-1.73l.43-.25a2 2 0 0 1 2 0l.15.08a2 2 0 0 0 2.73-.73l.22-.39a2 2 0 0 0-.73-2.73l-.15-.08a2 2 0 0 1-1-1.74v-.5a2 2 0 0 1 1-1.74l.15-.09a2 2 0 0 0 .73-2.73l-.22-.38a2 2 0 0 0-2.73-.73l-.15.08a2 2 0 0 1-2 0l-.43-.25a2 2 0 0 1-1-1.73V4a2 2 0 0 0-2-2z" />
            </svg>
          </button>
          <WindowControls />
        </span>
      </div>
      <div class="search" data-tauri-drag-region>
        <span class="search-icon" data-tauri-drag-region>
          <svg viewBox="0 0 24 24" aria-hidden="true">
            <circle cx="11" cy="11" r="6.5" />
            <path d="M16 16l4.5 4.5" />
          </svg>
        </span>
        <input
          ref="searchEl"
          v-model="query"
          type="text"
          :placeholder="t('searchPlaceholder')"
          :title="t('searchHint')"
          spellcheck="false"
          @input="selected = 0"
        />
        <div class="privacy" data-tauri-drag-region>
          <svg viewBox="0 0 24 24" aria-hidden="true">
            <rect x="6" y="11" width="12" height="9" rx="2.5" />
            <path d="M8.5 11V8a3.5 3.5 0 0 1 7 0v3" />
          </svg>
          {{ t("localOnly") }}
        </div>
      </div>
      <div class="tabs" data-tauri-drag-region>
        <div class="seg" role="tablist" :aria-label="t('filterTabs')">
          <button
            v-for="item in filters"
            :key="item.id"
            type="button"
            role="tab"
            :class="{ on: filter === item.id }"
            :aria-selected="filter === item.id"
            @click="selectFilter(item.id)"
          >
            {{ item.label }} <em>{{ filterCounts[item.id] }}</em>
          </button>
        </div>
      </div>
    </header>

    <p v-if="settingsStore.settings.pauseRecording" class="paused">{{ t("pausedBanner") }}</p>

    <div class="body">
      <section
        v-if="filtered.length"
        ref="listEl"
        class="list"
        role="listbox"
        :aria-label="t('clipHistory')"
        @scroll="onListScroll"
      >
        <div class="list-spacer" :style="{ height: `${windowed.total}px` }">
          <div class="list-window" :style="{ transform: `translateY(${windowed.offset}px)` }">
            <template v-for="row in windowed.rows" :key="row.key">
              <div v-if="row.type === 'group'" class="grp" role="presentation">{{ row.label }}</div>
              <button
                v-else
                type="button"
                class="item"
                role="option"
                :aria-selected="row.index === selected"
                :class="{ on: row.index === selected, kept: row.clip.pinned }"
                @click="selectItem(row.index)"
                @dblclick="pasteSelected($event.shiftKey)"
              >
                <span v-if="thumbs[row.clip.id]" class="tile shot">
                  <img :src="thumbs[row.clip.id]" alt="" />
                </span>
                <span v-else class="tile" :class="row.clip.kind">
                  <svg v-if="row.clip.kind === 'link'" viewBox="0 0 24 24">
                    <path d="M10 14a4 4 0 0 0 5.7 0l3-3a4 4 0 0 0-5.7-5.7l-1 1" />
                    <path d="M14 10a4 4 0 0 0-5.7 0l-3 3a4 4 0 0 0 5.7 5.7l1-1" />
                  </svg>
                  <svg v-else-if="row.clip.kind === 'code'" viewBox="0 0 24 24">
                    <path d="M9 8L5 12l4 4" />
                    <path d="M15 8l4 4-4 4" />
                  </svg>
                  <svg v-else-if="row.clip.kind === 'image'" viewBox="0 0 24 24">
                    <rect x="4" y="5" width="16" height="14" rx="2.5" />
                    <circle cx="9" cy="10" r="1.6" />
                    <path d="M5 17l4.5-4.5 3.5 3.5 2.5-2.5L19 17" />
                  </svg>
                  <svg v-else viewBox="0 0 24 24">
                    <path d="M5 7h14M5 12h14M5 17h9" />
                  </svg>
                </span>
                <span class="meta">
                  <span class="title" :class="{ mono: row.clip.kind === 'link' || row.clip.kind === 'code' }">
                    <template v-for="(part, index) in titleParts(row.clip)" :key="index">
                      <span v-if="partClass(part)" :class="partClass(part)">{{ part.text }}</span>
                      <template v-else>{{ part.text }}</template>
                    </template>
                  </span>
                  <span class="sub">
                    {{ itemSub(row.clip) }}
                    <i v-if="row.clip.ocrStatus === 'pending'" class="spin" aria-hidden="true"></i>
                  </span>
                </span>
                <span class="time">{{ relativeTime(row.clip.createdAt) }}</span>
                <svg v-if="row.clip.pinned" class="dogear" viewBox="0 0 26 26" aria-hidden="true">
                  <path d="M26 0 L7 0 L26 19 Z" fill="color-mix(in srgb, var(--text) 18%, transparent)" />
                  <path d="M26 0 L11 0 L26 15 Z" fill="var(--warn)" />
                  <path d="M12.2 1.2 L24.8 13.8" stroke="rgba(255,255,255,0.8)" stroke-width="1.15" fill="none" />
                </svg>
              </button>
            </template>
          </div>
        </div>
      </section>
      <section v-else class="list empty">
        <p v-if="clips.length === 0">{{ t("emptyHistory", { shortcut: settingsStore.settings.summonShortcut }) }}</p>
        <p v-else>{{ t("emptySearch") }}</p>
      </section>

      <section v-if="current" class="preview">
        <div class="ph">
          <div>
            <div class="name">{{ kindLabel(current) }}</div>
            <div v-if="shownSource(current)" class="source">{{ shownSource(current) }}</div>
          </div>
          <div class="ph-actions">
            <button
              type="button"
              class="icon"
              :class="{ on: current.pinned }"
              :aria-pressed="current.pinned"
              :aria-label="current.pinned ? t('unfavorite') : t('favorite')"
              :title="current.pinned ? t('unfavorite') : t('favorite')"
              @click="toggleFavorite($event)"
            >
              <svg viewBox="0 0 24 24" aria-hidden="true">
                <path d="M12 3.2l2.4 4.9 5.4.8-3.9 3.8.9 5.4L12 15.8 7.2 18.1l.9-5.4L4.2 8.9l5.4-.8L12 3.2z" />
              </svg>
              {{ t("favorite") }}
            </button>
            <button
              type="button"
              class="icon danger"
              :aria-label="t('removeItem')"
              :title="t('removeItem')"
              @click="deleteSelected($event)"
            >
              <svg viewBox="0 0 24 24" aria-hidden="true">
                <path d="M4 7h16" />
                <path d="M9 7V5a1 1 0 0 1 1-1h4a1 1 0 0 1 1 1v2" />
                <path d="M8 7l1 13h6l1-13" />
              </svg>
              {{ t("removeItem") }}
            </button>
            <div class="when">{{ relativeTime(current.createdAt) }}</div>
          </div>
        </div>

        <template v-if="current.kind === 'image'">
          <div class="actions">
            <button type="button" class="btn" @click="copySelected(false, $event)">{{ t("copyImage") }}</button>
            <button
              type="button"
              class="btn"
              :disabled="current.ocrStatus !== 'done'"
              @click="copySelected(true, $event)"
            >
              {{ t("copyText") }}
            </button>
            <button type="button" class="btn pri" @click="pasteSelected(false, $event)">{{ t("paste") }}</button>
          </div>
          <div class="shotbox">
            <button
              v-if="currentImage"
              type="button"
              class="shotbtn"
              :aria-label="t('viewImage')"
              :title="t('viewImageHint')"
              @click.stop="openImage"
            >
              <img :src="currentImage" :alt="imageSize(current)" draggable="false" />
            </button>
            <p v-else>{{ t("loadingImage") }}</p>
          </div>
          <div class="ocr" :class="{ filled: currentText }">
            <div class="ocr-head">
              <span :class="{ ok: current.ocrStatus === 'done' }">
                {{ ocrLabel(current) }}
                <template v-if="current.ocrStatus === 'done' && current.ocrLang">
                  · {{ current.ocrLang }}
                </template>
              </span>
              <button
                type="button"
                :class="current.ocrStatus === 'none' ? 'btn pri prompt' : 'link'"
                :disabled="current.ocrStatus === 'pending'"
                @click="recognizeSelected($event)"
              >
                {{ current.ocrStatus === "none" ? t("recognize") : t("recognizeAgain") }}
              </button>
            </div>
            <div v-if="currentText" class="card">
              <template v-for="(part, index) in previewParts" :key="index">
                <span v-if="partClass(part)" :class="partClass(part)">{{ part.text }}</span>
                <template v-else>{{ part.text }}</template>
              </template>
            </div>
          </div>
          <div class="facts">
            <span><b>{{ current.width ?? 0 }}</b> × <b>{{ current.height ?? 0 }}</b> {{ t("pixels") }}</span>
            <i></i>
            <span><b>{{ currentText.length }}</b> {{ t("chars") }}</span>
          </div>
        </template>

        <template v-else>
          <div class="actions" :class="{ 'with-switch': current.kind === 'code' }">
            <div v-if="current.kind === 'code'" class="seg mini" role="tablist" :aria-label="t('codeView')">
              <button
                v-for="mode in codeModes"
                :key="mode.id"
                type="button"
                role="tab"
                :class="{ on: codeView === mode.id }"
                :aria-selected="codeView === mode.id"
                :aria-label="mode.label"
                @click="selectCodeView(mode.id)"
              >
                {{ mode.label }}
              </button>
            </div>
            <button v-if="current.kind === 'link'" type="button" class="btn" @click="openSelected($event)">{{ t("open") }}</button>
            <button type="button" class="btn" @click="copySelected(false, $event)">{{ t("copy") }}</button>
            <button type="button" class="btn pri" @click="pasteSelected(false, $event)">{{ t("paste") }}</button>
          </div>
          <div class="card" :class="{ mono: current.kind !== 'text' }">
            <template v-for="(part, index) in previewParts" :key="index">
              <span v-if="partClass(part)" :class="partClass(part)">{{ part.text }}</span>
              <template v-else>{{ part.text }}</template>
            </template>
          </div>
          <div class="facts">
            <span><b>{{ displayLineCount }}</b> {{ t("lines") }}</span>
            <i></i>
            <span><b>{{ displayContent.length }}</b> {{ t("chars") }}</span>
          </div>
          <div
            v-if="(current.kind === 'text' || current.kind === 'code') && colors.length"
            class="spotted"
            :class="{ many: colors.length > 1 }"
          >
            <div class="sec-title">{{ t("alsoFound") }}</div>
            <div v-for="color in colors" :key="color.hex" class="card colorcard">
              <div class="swatch" :style="{ background: color.hex }"></div>
              <div class="vals">
                <span>HEX</span><code>{{ color.hex }}</code>
                <span>RGB</span><code>{{ color.rgb }}</code>
                <span>HSL</span><code>{{ color.hsl }}</code>
              </div>
              <button type="button" class="btn" @click="copyColor(color.rgb, $event)">
                <svg viewBox="0 0 24 24" aria-hidden="true">
                  <rect x="9" y="9" width="13" height="13" rx="2" />
                  <path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1" />
                </svg>
                {{ t("copyRgb") }}
              </button>
            </div>
          </div>
        </template>

        <p v-if="notice" class="notice" role="status" aria-live="polite">{{ notice }}</p>
      </section>
      <section v-else class="preview quiet">
        <p>{{ t("previewEmpty") }}</p>
        <p v-if="notice" class="notice" role="status" aria-live="polite">{{ notice }}</p>
      </section>
    </div>

    <footer>
      <div class="keys">
        <span>
          <i class="keycap"><svg class="keyico" viewBox="0 0 24 24" aria-hidden="true"><path d="M12 19V5" /><path d="M6 11l6-6 6 6" /></svg></i>
          <i class="keycap"><svg class="keyico" viewBox="0 0 24 24" aria-hidden="true"><path d="M12 5v14" /><path d="M6 13l6 6 6-6" /></svg></i>
          {{ t("select") }}
        </span>
        <span>
          <i class="keycap"><svg class="keyico" viewBox="0 0 24 24" aria-hidden="true"><path d="M9 10l-4 4 4 4" /><path d="M5 14h9a4 4 0 0 0 4-4V6" /></svg></i>
          {{ t("paste") }}
        </span>
        <span>
          <i class="keycap"><svg class="keyico" viewBox="0 0 24 24" aria-hidden="true"><path d="M12 5l5 6h-3.2v7h-3.6v-7H7L12 5z" /><path d="M8 20h8" /></svg></i>
          <i class="keycap"><svg class="keyico" viewBox="0 0 24 24" aria-hidden="true"><path d="M9 10l-4 4 4 4" /><path d="M5 14h9a4 4 0 0 0 4-4V6" /></svg></i>
          {{ t("pasteText") }}
        </span>
        <span><kbd>Esc</kbd> {{ t("close") }}</span>
      </div>
      <div class="count" :title="t('historyLimit')">{{ footerCountText }}</div>
    </footer>
    <ImageViewerModal
      :open="imageOpen && Boolean(current && currentImage)"
      :clip-id="current?.id ?? null"
      :src="currentImage"
      :alt="current ? imageSize(current) : ''"
      :label="t('viewImage')"
      :close-label="t('close')"
      @close="closeImage"
    />
    <FirstRunGuide v-if="settingsStore.guideOpen" />
  </main>
</template>

<style scoped>
.panel {
  position: relative;
  box-sizing: border-box;
  height: 100%;
  display: flex;
  flex-direction: column;
  background: var(--panel);
  color: var(--text);
  border: 1px solid var(--panel-border);
  border-radius: var(--r-panel);
  overflow: hidden;
  box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.35);
}
.panel:focus, .seg button:focus-visible, .item:focus-visible { outline: none; }
.top {
  padding: 14px 20px 0;
  cursor: grab;
}
.brand {
  height: 28px;
  display: flex;
  align-items: center;
  gap: 8px;
  margin-bottom: 10px;
  cursor: grab;
}
.brand .actions {
  margin-left: auto;
  display: flex;
  align-items: center;
  gap: 2px;
}
.brand > img,
.brand > span:not(.actions) {
  pointer-events: none;
}
.brand img {
  width: 22px;
  height: 22px;
  border-radius: 6px;
  display: block;
}
.brand span {
  font-size: 15px;
  font-weight: 650;
  letter-spacing: -0.02em;
}
.gear {
  -webkit-app-region: no-drag;
  app-region: no-drag;
  width: 28px;
  height: 28px;
  display: flex;
  align-items: center;
  justify-content: center;
  border: 0;
  border-radius: var(--r-ctl);
  background: transparent;
  color: var(--text-2);
  cursor: pointer;
}
.gear:hover {
  background: var(--fill);
  color: var(--text);
}
.gear.on {
  color: var(--accent);
  background: var(--accent-soft);
}
.gear.on:hover {
  color: var(--accent);
  background: var(--accent-soft);
}
.gear svg {
  width: 16px;
  height: 16px;
  stroke: currentColor;
  fill: none;
  stroke-width: 1.8;
  stroke-linecap: round;
  stroke-linejoin: round;
}
.paused {
  margin: 0 20px 8px;
  padding: 8px 10px;
  border-radius: var(--r-ctl);
  background: var(--fill);
  color: var(--text-2);
  font-size: 12px;
}
.search-icon {
  display: flex;
  flex: none;
  cursor: grab;
}
.search-icon svg,
.privacy svg {
  pointer-events: none;
}
.search {
  height: 46px;
  border-radius: 13px;
  background: var(--fill);
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 0 8px 0 14px;
}
.search svg {
  width: 18px;
  height: 18px;
  stroke: var(--text-2);
  fill: none;
  stroke-width: 1.9;
  stroke-linecap: round;
  stroke-linejoin: round;
  flex: none;
}
.search input {
  -webkit-app-region: no-drag;
  app-region: no-drag;
  cursor: text;
  flex: 1;
  min-width: 0;
  height: 100%;
  border: 0;
  background: transparent;
  color: var(--text);
  font: inherit;
  font-size: 16px;
  outline: none;
}
.search input::placeholder {
  color: var(--text-3);
}
.privacy {
  cursor: grab;
  display: flex;
  align-items: center;
  gap: 5px;
  flex: none;
  font-size: 11.5px;
  color: var(--text-2);
  padding: 4px 9px;
  border-radius: 999px;
  background: var(--fill-2);
  border: 1px solid var(--card-border);
}
.privacy svg {
  width: 12px;
  height: 12px;
  stroke: var(--good);
  stroke-width: 2;
}
.tabs {
  margin: 14px 0 12px;
  cursor: grab;
  display: flex;
  align-items: center;
}
.seg {
  display: inline-flex;
  max-width: 100%;
  overflow-x: auto;
  scrollbar-width: none;
  padding: 3px;
  border-radius: 11px;
  background: var(--fill);
  gap: 1px;
}
.seg::-webkit-scrollbar {
  display: none;
}
.seg button {
  flex: none;
  border: 0;
  background: transparent;
  color: var(--text-2);
  font: inherit;
  font-size: 13px;
  font-weight: 500;
  padding: 6px 14px;
  border-radius: 8px;
  cursor: pointer;
}
.seg button em {
  font-style: normal;
  font-size: 11px;
  color: var(--text-3);
  margin-left: 4px;
}
.seg button.on {
  background: var(--seg-thumb);
  color: var(--text);
  box-shadow: var(--seg-shadow);
}
.body {
  flex: 1;
  min-height: 0;
  min-width: 0;
  overflow: hidden;
  display: grid;
  grid-template-columns: clamp(236px, 40vw, 340px) minmax(0, 1fr);
  border-top: 1px solid var(--sep);
}
.list {
  min-height: 0;
  min-width: 0;
  overflow: auto;
  overflow-anchor: none;
  padding: 0 8px;
  border-right: 1px solid var(--sep);
}
.list-spacer {
  position: relative;
  width: 100%;
}
.list-window {
  position: absolute;
  top: 0;
  left: 0;
  right: 0;
}
.list.empty,
.preview.quiet {
  display: flex;
  align-items: center;
  justify-content: center;
  color: var(--text-2);
  padding: 24px;
  text-align: center;
}
.grp {
  box-sizing: border-box;
  height: 28px;
  margin: 0;
  overflow: hidden;
  white-space: nowrap;
  font-size: 11.5px;
  font-weight: 600;
  line-height: 14px;
  color: var(--text-3);
  padding: 10px 10px 4px;
}
.item {
  position: relative;
  overflow: hidden;
  box-sizing: border-box;
  width: 100%;
  height: 54px;
  min-height: 54px;
  max-height: 54px;
  margin: 0;
  display: flex;
  align-items: center;
  gap: 11px;
  padding: 8px 10px;
  border: 0;
  border-radius: var(--r-item);
  background: transparent;
  color: inherit;
  font: inherit;
  text-align: left;
  cursor: pointer;
}
.item.on {
  background: var(--accent-soft);
  box-shadow: inset 0 0 0 1px var(--accent-ring);
}
.item.kept {
  padding-right: 18px;
}
.dogear {
  position: absolute;
  top: 0;
  right: 0;
  width: 26px;
  height: 26px;
  pointer-events: none;
}
.tile {
  width: 38px;
  height: 38px;
  border-radius: 10px;
  flex: none;
  display: grid;
  place-items: center;
}
.tile.text {
  color: var(--tile-text);
  background: color-mix(in srgb, var(--tile-text) 14%, transparent);
}
.tile.link {
  color: var(--tile-link);
  background: color-mix(in srgb, var(--tile-link) 14%, transparent);
}
.tile.code {
  color: var(--tile-code);
  background: color-mix(in srgb, var(--tile-code) 14%, transparent);
}
.tile.image {
  color: var(--tile-image);
  background: color-mix(in srgb, var(--tile-image) 14%, transparent);
}
.tile.shot {
  overflow: hidden;
  background: var(--fill);
  box-shadow: inset 0 0 0 1px var(--card-border);
}
.tile.shot img {
  width: 100%;
  height: 100%;
  object-fit: cover;
  display: block;
}
.tile svg {
  width: 18px;
  height: 18px;
  fill: none;
  stroke: currentColor;
  stroke-width: 1.8;
  stroke-linecap: round;
  stroke-linejoin: round;
}
.meta {
  flex: 1;
  min-width: 0;
}
.title {
  display: block;
  font-size: 13.5px;
  font-weight: 500;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}
.hit {
  background: var(--accent-soft);
  color: var(--accent);
  border-radius: 3px;
}
.tok-key,
.tok-kw {
  color: var(--tile-code);
}
.tok-str {
  color: var(--accent);
}
.tok-num {
  color: var(--warn);
}
.tok-bool,
.tok-attr {
  color: var(--text-2);
}
.tok-note {
  color: var(--text-3);
}
.title.mono,
.card.mono {
  font-family: var(--font-mono);
  font-size: 12.5px;
}
.sub,
.time,
.when,
.facts,
.count {
  color: var(--text-3);
  font-size: 11.5px;
}
.sub {
  display: block;
  margin-top: 2px;
  color: var(--text-2);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}
.time {
  flex: none;
  align-self: flex-start;
  margin-top: 3px;
}
.preview {
  min-width: 0;
  min-height: 0;
  overflow: hidden;
  padding: 18px 20px 12px;
  display: flex;
  flex-direction: column;
  gap: 12px;
}
.ph {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
}
.ph > div:first-child {
  min-width: 0;
  overflow: hidden;
}
.ph-actions {
  display: flex;
  align-items: center;
  gap: 4px;
  flex: none;
}
.ph-actions .when {
  margin-left: 8px;
}
.icon {
  height: 28px;
  display: inline-flex;
  align-items: center;
  gap: 4px;
  padding: 0 8px;
  border: 0;
  border-radius: var(--r-ctl);
  background: transparent;
  color: var(--text-2);
  font: inherit;
  font-size: 12.5px;
  font-weight: 550;
  cursor: pointer;
  white-space: nowrap;
}
.icon:hover {
  background: var(--fill);
  color: var(--text);
}
.icon.on {
  color: var(--warn);
}
.icon.on svg {
  fill: currentColor;
}
.icon.danger:hover {
  color: var(--danger);
}
.icon svg {
  width: 16px;
  height: 16px;
  stroke: currentColor;
  fill: none;
  stroke-width: 1.8;
  stroke-linecap: round;
  stroke-linejoin: round;
}
.name {
  font-size: 15px;
  font-weight: 600;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}
.source {
  margin-top: 2px;
  color: var(--text-3);
  font-size: 12px;
  font-weight: 550;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}
.actions {
  display: flex;
  justify-content: flex-end;
  align-items: center;
  flex-wrap: wrap;
  gap: 8px;
}
.actions.with-switch {
  justify-content: flex-start;
}
.actions.with-switch .seg {
  margin-right: auto;
}
.seg.mini {
  height: 32px;
  padding: 2px;
  border-radius: 9px;
  box-sizing: border-box;
}
.seg.mini button {
  height: 28px;
  padding: 0 10px;
  font-size: 12.5px;
  font-weight: 550;
  line-height: 28px;
  border-radius: 7px;
  white-space: nowrap;
}
.btn {
  height: 32px;
  padding: 0 13px;
  border: 0;
  border-radius: 9px;
  background: var(--fill);
  color: var(--text);
  font: inherit;
  font-size: 12.5px;
  font-weight: 550;
  cursor: pointer;
  display: inline-flex;
  align-items: center;
  gap: 6px;
}
.btn svg {
  width: 14px;
  height: 14px;
  stroke: currentColor;
  fill: none;
  stroke-width: 1.8;
  stroke-linecap: round;
  stroke-linejoin: round;
}
.preview > .card {
  min-height: 96px;
}
.spotted {
  display: flex;
  flex-direction: column;
  gap: 8px;
  flex: none;
  min-height: 0;
  max-height: min(220px, 48%);
  overflow: auto;
}
.spotted.many {
  gap: 6px;
}
.spotted.many .card.colorcard {
  gap: 10px;
  padding: 8px 10px;
}
.spotted.many .swatch {
  width: 40px;
  height: 40px;
  border-radius: 12px;
}
.spotted.many .btn {
  height: 28px;
  padding: 0 10px;
}
.sec-title {
  font-size: 11.5px;
  font-weight: 600;
  color: var(--text-3);
}
.card.colorcard {
  flex: none;
  min-height: 0;
  overflow: visible;
  white-space: normal;
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 10px 14px;
  padding: 12px;
  line-height: 1.4;
}
.swatch {
  width: 64px;
  height: 64px;
  border-radius: 16px;
  flex: none;
  box-shadow: inset 0 0 0 1px var(--card-border);
}
.vals {
  flex: 1 1 130px;
  min-width: 0;
  display: grid;
  grid-template-columns: auto minmax(0, 1fr);
  gap: 3px 12px;
  font-size: 12px;
}
.vals span {
  color: var(--text-3);
}
.vals code {
  font-family: var(--font-mono);
  font-size: 12px;
  color: var(--text);
  overflow-wrap: anywhere;
}
.btn.pri {
  background: var(--accent);
  color: var(--on-accent);
}
.btn:disabled {
  color: var(--text-3);
  cursor: default;
}
.link {
  border: 0;
  background: transparent;
  color: var(--accent);
  font: inherit;
  font-size: 11.5px;
  font-weight: 550;
  padding: 0;
  cursor: pointer;
}
/* 图片按原比例完整放进剩余空间。百分比高度在网格里经常算不成，
   图片会按宽度撑开后被上下裁掉，所以改成绝对定位再 object-fit。 */
.shotbox {
  flex: 1 1 0;
  min-height: 0;
  position: relative;
  overflow: hidden;
  background: var(--card);
  border: 1px solid var(--card-border);
  border-radius: var(--r-card);
  color: var(--text-3);
}
.shotbtn {
  position: absolute;
  inset: 10px;
  width: calc(100% - 20px);
  height: calc(100% - 20px);
  padding: 0;
  border: 0;
  border-radius: 6px;
  background: transparent;
  cursor: zoom-in;
  display: block;
}
.shotbtn img {
  width: 100%;
  height: 100%;
  object-fit: contain;
  border-radius: 6px;
  display: block;
}
.shotbox p {
  margin: 0;
  position: absolute;
  inset: 0;
  display: grid;
  place-items: center;
  font-size: 12px;
}
@media (max-width: 720px) {
  .seg button {
    padding: 6px 10px;
  }
  .preview {
    padding: 14px 16px 12px;
  }
  .swatch {
    width: 48px;
    height: 48px;
    border-radius: 12px;
  }
}
.ocr {
  flex: 0 0 auto;
  min-height: 0;
  display: flex;
  flex-direction: column;
  gap: 6px;
}
.ocr.filled {
  flex: 1 1 0;
}
.ocr-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  color: var(--text-2);
  font-size: 11.5px;
}
.ocr-head .prompt {
  flex: none;
  height: 28px;
  padding: 0 14px;
}
.ocr-head .ok {
  color: var(--good);
}
.ocr .card {
  flex: 1 1 0;
  min-height: 0;
  padding: 10px 12px;
  line-height: 1.6;
}
.spin {
  display: inline-block;
  width: 9px;
  height: 9px;
  margin-left: 5px;
  vertical-align: -1px;
  border: 1.5px solid var(--accent-ring);
  border-top-color: var(--accent);
  border-radius: 50%;
  animation: spin 0.8s linear infinite;
}
@keyframes spin {
  to {
    transform: rotate(360deg);
  }
}
@media (prefers-reduced-motion: reduce) {
  .spin {
    animation: none;
  }
}
.card {
  flex: 1;
  min-height: 0;
  overflow: auto;
  white-space: pre-wrap;
  overflow-wrap: anywhere;
  word-break: break-word;
  background: var(--card);
  border: 1px solid var(--card-border);
  border-radius: var(--r-card);
  padding: 14px 16px;
  line-height: 1.7;
}
.facts {
  display: flex;
  align-items: center;
  gap: 10px;
}
.facts b {
  color: var(--text);
  font-weight: 600;
}
.facts i {
  width: 3px;
  height: 3px;
  border-radius: 50%;
  background: var(--text-3);
}
.notice {
  margin: 0;
  color: var(--text-2);
  font-size: 12px;
}
footer {
  min-height: 48px;
  border-top: 1px solid var(--sep);
  display: flex;
  align-items: center;
  justify-content: space-between;
  flex-wrap: wrap;
  padding: 8px 18px;
  gap: 8px 12px;
}
.keys {
  display: flex;
  flex-wrap: wrap;
  gap: 8px 14px;
  color: var(--text-2);
  font-size: 12px;
  min-width: 0;
}
.keys span {
  display: flex;
  align-items: center;
  gap: 6px;
}
.keycap {
  width: 22px;
  height: 22px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  border-radius: 7px;
  background: var(--kbd-bg);
  border: 1px solid var(--kbd-border);
  color: var(--text-2);
  flex: none;
}
.keyico {
  width: 13px;
  height: 13px;
  stroke: currentColor;
  fill: none;
  stroke-width: 1.8;
  stroke-linecap: round;
  stroke-linejoin: round;
}
kbd {
  font-family: var(--font-ui);
  font-size: 11px;
  font-weight: 600;
  color: var(--text-2);
  background: var(--kbd-bg);
  border: 1px solid var(--kbd-border);
  border-bottom-width: 1.5px;
  border-radius: 6px;
  padding: 1px 6px;
  line-height: 1.5;
}
</style>
