<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, ref, watch } from "vue";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import markUrl from "../src-tauri/icons/128x128.png";
import { useSettingsStore } from "./stores/settings";
import { useI18n } from "./composables/useI18n";
import { useClipMedia } from "./composables/useClipMedia";
import SettingsView from "./views/SettingsView.vue";
import WindowControls from "./components/WindowControls.vue";
import FirstRunGuide from "./components/FirstRunGuide.vue";
import ImageViewerModal from "./components/ImageViewerModal.vue";
import ClipList from "./components/ClipList.vue";
import ClipPreview from "./components/ClipPreview.vue";
import { imageSize, shownSource } from "./clipFormat";
import { searchText, type SearchText } from "./listWindow";
import { clipMatches, parseSearch } from "./searchQuery";
import { errorMessage, isTauri } from "./utils/runtime";
import {
  armWindowDrag,
  copyClip,
  copyPlain,
  deleteClip,
  getEffectState,
  hidePanel,
  listClips,
  openLink,
  pasteClip,
  retryOcr,
  setImageViewer,
  setSearchNonempty,
  setSettingsOpen,
  startCapture,
  toggleClipPin,
  type Clip,
  type ClipsChanged,
  type CodeView,
  type OcrUpdate,
} from "./api";

type FilterId = "all" | "kept" | "text" | "link" | "image" | "code";

const PENDING_OCR_LIMIT = 64;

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

const view = ref<"history" | "settings">("history");
const clips = ref<Clip[]>([]);
const query = ref("");
const filter = ref<FilterId>("all");
const selected = ref(0);
const imageOpen = ref(false);
const codeView = ref<CodeView>("pretty");
const notice = ref("");
const clockNow = ref(Date.now());
const searchEl = ref<HTMLInputElement | null>(null);
const panelEl = ref<HTMLElement | null>(null);
const listRef = ref<InstanceType<typeof ClipList> | null>(null);
const previewRef = ref<InstanceType<typeof ClipPreview> | null>(null);

const searchCache = new Map<number, { text: SearchText; content: string; ocr: string; source: string }>();
const pendingOcr = new Map<number, OcrUpdate>();
let dismissGuard: { x: number; y: number; until: number } | null = null;
let lastVisibleImageIds: number[] = [];
let noticeTimer = 0;
let clockTimer = 0;
let suppressNoticeClear = false;
let pasting = false;
let deleting = false;
let togglingPin = false;
let autoScrollSelected = false;
let historyReady = false;
let dirtyDuringInit = false;
let unlisten: UnlistenFn[] = [];
let disposed = false;

const clipMap = computed(() => {
  const map = new Map<number, Clip>();
  for (const clip of clips.value) map.set(clip.id, clip);
  return map;
});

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

function cachedSearchText(clip: Clip) {
  const ocr = clip.ocrText ?? "";
  const source = shownSource(clip.sourceApp, settingsStore.settings.showSource);
  const found = searchCache.get(clip.id);
  if (found && found.content === clip.content && found.ocr === ocr && found.source === source) return found.text;
  const text = searchText(clip.content, ocr, source);
  searchCache.set(clip.id, { text, content: clip.content, ocr, source });
  return text;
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

const media = useClipMedia(clipMap, current, showNotice);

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

function dropClipCache(id: number) {
  searchCache.delete(id);
  pendingOcr.delete(id);
  media.dropMediaCache(id);
  previewRef.value?.dropCache(id);
}

function onVisibleImages(ids: number[]) {
  lastVisibleImageIds = ids;
  media.loadVisibleThumbs(ids);
}

watch(
  () => (current.value?.kind === "image" ? current.value.id : null),
  () => {
    media.loadVisibleThumbs(lastVisibleImageIds);
  },
);

watch([query, filter], () => {
  selected.value = 0;
  listRef.value?.resetScroll();
});

watch(
  () => settingsStore.settings.showSource,
  () => searchCache.clear(),
);

function restoreSelection(activeId: number | null, reveal = false) {
  let nextIndex = selected.value;
  if (activeId !== null) {
    const index = filtered.value.findIndex((clip) => clip.id === activeId);
    if (index >= 0) {
      nextIndex = index;
    } else if (nextIndex >= filtered.value.length) {
      nextIndex = Math.max(0, filtered.value.length - 1);
    }
  } else if (nextIndex >= filtered.value.length) {
    nextIndex = Math.max(0, filtered.value.length - 1);
  }
  if (reveal) {
    selectAndReveal(nextIndex);
  } else {
    selected.value = nextIndex;
  }
}

async function refresh() {
  const activeId = current.value?.id ?? null;
  searchCache.clear();
  const next = await listClips();
  if (disposed) return;
  const validIds = new Set(next.map((clip) => clip.id));
  media.pruneMediaCache(validIds);
  previewRef.value?.pruneCache(validIds);
  clips.value = next;
  restoreSelection(activeId);
  void media.loadFullImage();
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
    media.clearThumbMiss(step.clip.id);
    next.unshift(step.clip);
  }
  clips.value = next;
  restoreSelection(activeId);
  void media.loadFullImage();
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
  const clip = clipMap.value.get(update.id);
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

function clipView(clip: Clip | undefined): CodeView {
  return clip?.kind === "code" ? codeView.value : "raw";
}

function focusPanel() {
  panelEl.value?.focus({ preventScroll: true });
}

function focusSearch() {
  if (settingsStore.guideOpen || view.value !== "history") return;
  void nextTick(() => {
    if (settingsStore.guideOpen || view.value !== "history") return;
    searchEl.value?.focus();
  });
}

function releaseMouseFocus(event?: MouseEvent) {
  if (event && event.detail > 0) focusPanel();
}

function restorePanelFocusIfLost() {
  void nextTick(() => {
    if (view.value !== "history" || settingsStore.guideOpen) return;
    const active = document.activeElement;
    if (!active || active === document.body || active === document.documentElement) {
      focusPanel();
    }
  });
}

function togglePinned(event?: MouseEvent) {
  releaseMouseFocus(event);
  if (settingsStore.settings.autoHide) return;
  void settingsStore.update((cur) => ({ pinned: !cur.pinned })).catch(() => {});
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
    showNotice(errorMessage(err));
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
    showNotice(errorMessage(err));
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
    showNotice(errorMessage(err));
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
    if (disposed) return;
    const activeId = current.value?.id ?? null;
    const target = clipMap.value.get(id);
    if (target) target.pinned = pinned;
    restoreSelection(activeId, true);
    restorePanelFocusIfLost();
  } catch (err) {
    showNotice(errorMessage(err));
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
    if (disposed) return;
    const activeId = current.value?.id ?? null;
    const index = clips.value.findIndex((item) => item.id === id);
    if (index >= 0) clips.value.splice(index, 1);
    dropClipCache(id);
    restoreSelection(activeId === id ? null : activeId, true);
    showNotice(t("removedItem"));
    restorePanelFocusIfLost();
  } catch (err) {
    showNotice(errorMessage(err));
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
    restoreSelection(id, true);
    restorePanelFocusIfLost();
    await retryOcr(id).catch((err) => {
      const target = clipMap.value.get(id);
      if (target) {
        target.ocrStatus = previousStatus;
        target.ocrText = previousText;
        target.ocrLang = previousLang;
        searchCache.delete(id);
      }
      throw err;
    });
  } catch (err) {
    showNotice(errorMessage(err));
  }
}

async function copyColor(rgb: string, event?: MouseEvent) {
  releaseMouseFocus(event);
  clearNotice();
  try {
    await copyPlain(rgb);
    showNotice(t("copiedRgb"));
  } catch (err) {
    showNotice(errorMessage(err));
  }
}

function syncImageViewerFlag(open: boolean) {
  if (!isTauri()) return;
  void setImageViewer(open).catch(() => {});
}

function openImage() {
  if (settingsStore.guideOpen) return;
  if (current.value?.kind !== "image" || !media.currentImage.value) return;
  imageOpen.value = true;
  syncImageViewerFlag(true);
  void media.loadFullImage();
}

function closeImage(event?: Event) {
  if (!imageOpen.value) return;
  if (event instanceof MouseEvent) {
    dismissGuard = { x: event.clientX, y: event.clientY, until: performance.now() + 500 };
  }
  imageOpen.value = false;
  syncImageViewerFlag(false);
  void nextTick(() => {
    if (view.value === "history" && !settingsStore.guideOpen) focusPanel();
  });
}

watch(
  () => imageOpen.value && (!current.value || current.value.kind !== "image" || !media.currentImage.value),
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

function selectCodeView(mode: CodeView) {
  codeView.value = mode;
  focusPanel();
}

function selectAndReveal(index: number) {
  if (selected.value === index) {
    void nextTick(() => listRef.value?.scrollSelectedIntoView());
    return;
  }
  autoScrollSelected = true;
  selected.value = index;
}

function selectFilter(id: FilterId) {
  filter.value = id;
  selected.value = 0;
  focusPanel();
}

function selectItem(index: number) {
  selectAndReveal(index);
  focusPanel();
}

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

function editingText(event: KeyboardEvent) {
  const target = event.target;
  return target instanceof HTMLInputElement || target instanceof HTMLTextAreaElement;
}

function onKeydown(event: KeyboardEvent) {
  if (view.value !== "history" || settingsStore.guideOpen) return;
  if (imageOpen.value) {
    const target = event.target;
    if (target instanceof HTMLElement && target.closest(".viewer-x") && (event.key === "Enter" || event.key === " ")) {
      return;
    }
    event.preventDefault();
    return;
  }
  if (event.isComposing || event.keyCode === 229) return;
  const key = event.key.toLowerCase();
  if (event.key === "Tab" && !event.ctrlKey && !event.altKey && !event.metaKey) {
    event.preventDefault();
    cycleFilter(event.shiftKey);
    return;
  }
  if (key === "f" && (event.ctrlKey || event.metaKey) && !event.altKey && !event.shiftKey) {
    event.preventDefault();
    searchEl.value?.focus();
    searchEl.value?.select();
    return;
  }
  if (event.key === "ArrowDown" && !event.ctrlKey && !event.altKey && !event.metaKey) {
    if (document.activeElement !== searchEl.value) focusPanel();
    event.preventDefault();
    if (filtered.value.length === 0) return;
    selectAndReveal((selected.value + 1) % filtered.value.length);
  } else if (event.key === "ArrowUp" && !event.ctrlKey && !event.altKey && !event.metaKey) {
    if (document.activeElement !== searchEl.value) focusPanel();
    event.preventDefault();
    if (filtered.value.length === 0) return;
    selectAndReveal((selected.value - 1 + filtered.value.length) % filtered.value.length);
  } else if (
    event.key === "Enter" &&
    !event.repeat &&
    !event.ctrlKey &&
    !event.altKey &&
    !event.metaKey &&
    !focusedActionButton(event)
  ) {
    event.preventDefault();
    void pasteSelected(event.shiftKey);
  } else if (key === "o" && !event.repeat && event.ctrlKey && !event.altKey && !event.shiftKey && !event.metaKey) {
    event.preventDefault();
    void recognizeSelected();
  } else if (key === "p" && !event.repeat && (event.ctrlKey || event.metaKey) && !event.altKey && !event.shiftKey) {
    event.preventDefault();
    void toggleFavorite();
  } else if (
    event.key === "Delete" &&
    !event.repeat &&
    !event.ctrlKey &&
    !event.altKey &&
    !event.metaKey &&
    !editingText(event)
  ) {
    event.preventDefault();
    void deleteSelected();
  }
}

function captureScreen(event?: MouseEvent) {
  releaseMouseFocus(event);
  void startCapture().catch((err) => {
    showNotice(errorMessage(err));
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

watch(
  () => settingsStore.guideOpen,
  (open) => {
    if (open) {
      closeImage();
      view.value = "history";
    } else {
      focusSearch();
    }
  },
);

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
  if (!isTauri()) return;
  event.preventDefault();
  event.stopPropagation();
  void hidePanel().catch(() => {});
}

function dragWouldStart(event: MouseEvent) {
  if (event.button !== 0 || event.detail > 2) return false;
  const path = event.composedPath();
  for (const node of path) {
    if (!(node instanceof HTMLElement)) continue;
    const attr = node.getAttribute("data-tauri-drag-region");
    const blocksDrag =
      node.matches("input, button, a, select, textarea, label, summary") ||
      node.getAttribute("role") === "tab";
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
  void armWindowDrag().catch(() => {});
}

watch(query, (value) => {
  if (view.value !== "history" || !isTauri()) return;
  void setSearchNonempty(value.length > 0).catch(() => {});
});

watch(view, (next) => {
  if (!isTauri()) return;
  void setSettingsOpen(next === "settings").catch(() => {});
  void setSearchNonempty(next === "history" && query.value.length > 0).catch(() => {});
});

watch(
  () => current.value?.id ?? null,
  () => {
    if (!suppressNoticeClear) clearNotice();
    void media.loadFullImage();
  },
);

watch(selected, () => {
  if (!autoScrollSelected) return;
  autoScrollSelected = false;
  void nextTick(() => listRef.value?.scrollSelectedIntoView());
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

function onVisibilityChange() {
  if (document.hidden) {
    stopClock();
    if (!imageOpen.value) media.clearFullImageCache();
  } else {
    startClock();
    void media.loadFullImage();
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
  if (!isTauri()) return;
  window.addEventListener("mousedown", onDragPointerDown, true);
  let effectApplied = false;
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
          listRef.value?.resetScroll();
          clearNotice();
          void media.loadFullImage();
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
          effectApplied = true;
          document.documentElement.dataset.effect = event.payload.effect;
        }),
      ),
    ]);
  } catch (err) {
    showNotice(errorMessage(err));
  }
  if (disposed) return;
  const effectTask = getEffectState()
    .then((effect) => {
      if (!disposed && !effectApplied) {
        document.documentElement.dataset.effect = effect.effect;
      }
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
        showNotice(errorMessage(err));
        break;
      }
    } while (dirtyDuringInit && initPasses < 3 && !disposed);
    await effectTask;
  } finally {
    historyReady = true;
    if (!disposed) focusSearch();
  }
});

onUnmounted(() => {
  disposed = true;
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
      <ClipList
        ref="listRef"
        :clips="filtered"
        :total-clips-count="clips.length"
        :selected="selected"
        :query-lower="parsedSearch.text"
        :thumbs="media.thumbs.value"
        :show-source="settingsStore.settings.showSource"
        :clock-now="clockNow"
        :summon-shortcut="settingsStore.settings.summonShortcut"
        @select="selectItem"
        @paste="pasteSelected($event)"
        @visible-images="onVisibleImages"
      />
      <ClipPreview
        ref="previewRef"
        :clip="current"
        :image-src="media.currentImage.value"
        :query-lower="parsedSearch.text"
        :show-source="settingsStore.settings.showSource"
        :clock-now="clockNow"
        :notice="notice"
        :code-view="codeView"
        @select-code-view="selectCodeView"
        @toggle-favorite="toggleFavorite"
        @delete="deleteSelected"
        @copy="copySelected"
        @paste="pasteSelected"
        @open-link="openSelected"
        @recognize="recognizeSelected"
        @open-image="openImage"
        @copy-color="copyColor"
      />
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
      :open="imageOpen && Boolean(current && media.currentImage.value)"
      :clip-id="current?.id ?? null"
      :src="media.currentImage.value"
      :alt="current ? imageSize(current, locale) : ''"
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
  box-shadow: inset 0 1px 0 var(--panel-highlight);
}
.panel:focus,
.seg button:focus-visible {
  outline: none;
}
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
.brand > span:not(.actions) {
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
.count {
  color: var(--text-3);
  font-size: 11.5px;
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
@media (max-width: 720px) {
  .seg button {
    padding: 6px 10px;
  }
}
</style>
