<script setup lang="ts">
import { computed, nextTick, onUnmounted, ref, watch } from "vue";
import type { Clip } from "../api";
import {
  dayKey,
  dayLabel,
  firstLine,
  imageSize,
  itemSub,
  paintWithClasses,
  relativeTime,
} from "../clipFormat";
import { useI18n } from "../composables/useI18n";
import {
  ITEM_H,
  LIST_PAD_BOTTOM,
  layoutOffsets,
  revealScroll,
  visibleRange,
} from "../listWindow";

const props = defineProps<{
  clips: Clip[];
  totalClipsCount: number;
  selected: number;
  queryLower: string;
  thumbs: Record<number, string>;
  showSource: boolean;
  clockNow: number;
  summonShortcut: string;
}>();

const emit = defineEmits<{
  select: [index: number];
  paste: [asText: boolean];
  "visible-images": [ids: number[]];
}>();

const { t, locale } = useI18n();

type FlatRow =
  | { type: "group"; key: string; label: string }
  | { type: "item"; key: string; index: number; clip: Clip };

const titleCache = new WeakMap<Clip, string>();
const listEl = ref<HTMLElement | null>(null);
const scrollTop = ref(0);
const listHeight = ref(640);
let anchorId = 0;
let anchorDelta = 0;
let scrollRaf = 0;
let pendingScrollEl: HTMLElement | null = null;

function itemTitle(clip: Clip) {
  if (clip.kind === "image") return imageSize(clip, locale.value);
  let line = titleCache.get(clip);
  if (line === undefined) {
    line = firstLine(clip.content);
    titleCache.set(clip, line);
  }
  return line;
}

function titleParts(clip: Clip) {
  return paintWithClasses(itemTitle(clip), "plain", props.queryLower);
}

const todayKey = computed(() => dayKey(props.clockNow));

const groups = computed(() => {
  // 仅在跨天或切换语言时重算分组，避免 60s 相对时间定时器每分钟重建整个虚拟列表。
  const loc = locale.value;
  const [year, month, day] = todayKey.value.split("-").map(Number);
  const now = new Date(year, month - 1, day);
  const buckets = new Map<string, { label: string; items: { clip: Clip; index: number }[] }>();
  props.clips.forEach((clip, index) => {
    const key = dayKey(clip.createdAt);
    const existing = buckets.get(key);
    if (existing) {
      existing.items.push({ clip, index });
    } else {
      buckets.set(key, {
        label: dayLabel(clip.createdAt, now, loc),
        items: [{ clip, index }],
      });
    }
  });
  return [...buckets.entries()];
});

const flatRows = computed(() => {
  const out: FlatRow[] = [];
  for (const [key, group] of groups.value) {
    out.push({ type: "group", key: `g:${key}`, label: group.label });
    for (const item of group.items) {
      out.push({ type: "item", key: `i:${item.clip.id}`, index: item.index, clip: item.clip });
    }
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
  for (let index = range.start; index < rows.length; index += 1) {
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
  const rows = flatRows.value;
  const index = rows.findIndex((row) => row.type === "item" && row.index === props.selected);
  if (index < 0) return;
  let itemTop = rowLayout.value.offsets[index];
  let itemHeight = ITEM_H;
  if (props.selected === 0) {
    itemTop = 0;
  } else if (index > 0 && rows[index - 1].type === "group" && itemTop < el.scrollTop) {
    itemTop = rowLayout.value.offsets[index - 1];
    itemHeight = ITEM_H + (rowLayout.value.offsets[index] - itemTop);
  }
  if (index === rows.length - 1) {
    itemHeight += LIST_PAD_BOTTOM;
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

function resetScroll() {
  cancelPendingScroll();
  anchorId = 0;
  scrollTop.value = 0;
  if (listEl.value) listEl.value.scrollTop = 0;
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
    if (el.clientHeight > 0) listHeight.value = el.clientHeight;
  });
  observer.observe(el);
  if (el.clientHeight > 0) listHeight.value = el.clientHeight;
  if (props.selected > 0) {
    void nextTick(() => scrollSelectedIntoView());
  }
  onCleanup(() => observer.disconnect());
});

watch(flatRows, () => {
  void nextTick(() => restoreAnchor());
});

watch(
  () =>
    windowed.value.rows
      .flatMap((row) => (row.type === "item" && row.clip.kind === "image" ? [row.clip.id] : []))
      .join(","),
  (joined) => {
    emit("visible-images", joined ? joined.split(",").map(Number) : []);
  },
  { immediate: true },
);

onUnmounted(() => {
  cancelPendingScroll();
});

defineExpose({
  scrollSelectedIntoView,
  resetScroll,
});
</script>

<template>
  <section
    v-if="clips.length"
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
            @click="emit('select', row.index)"
            @dblclick="emit('paste', $event.shiftKey)"
          >
            <span v-if="thumbs[row.clip.id]" class="tile shot">
              <img :src="thumbs[row.clip.id]" alt="" />
            </span>
            <span v-else class="tile" :class="row.clip.kind">
              <svg v-if="row.clip.kind === 'link'" viewBox="0 0 24 24" aria-hidden="true">
                <path d="M10 14a4 4 0 0 0 5.7 0l3-3a4 4 0 0 0-5.7-5.7l-1 1" />
                <path d="M14 10a4 4 0 0 0-5.7 0l-3 3a4 4 0 0 0 5.7 5.7l1-1" />
              </svg>
              <svg v-else-if="row.clip.kind === 'code'" viewBox="0 0 24 24" aria-hidden="true">
                <path d="M9 8L5 12l4 4" />
                <path d="M15 8l4 4-4 4" />
              </svg>
              <svg v-else-if="row.clip.kind === 'image'" viewBox="0 0 24 24" aria-hidden="true">
                <rect x="4" y="5" width="16" height="14" rx="2.5" />
                <circle cx="9" cy="10" r="1.6" />
                <path d="M5 17l4.5-4.5 3.5 3.5 2.5-2.5L19 17" />
              </svg>
              <svg v-else viewBox="0 0 24 24" aria-hidden="true">
                <path d="M5 7h14M5 12h14M5 17h9" />
              </svg>
            </span>
            <span class="meta">
              <span class="title" :class="{ mono: row.clip.kind === 'link' || row.clip.kind === 'code' }">
                <template v-if="!queryLower">{{ itemTitle(row.clip) }}</template>
                <template v-else>
                  <template v-for="(part, partIndex) in titleParts(row.clip)" :key="partIndex">
                    <span v-if="part.cls" :class="part.cls">{{ part.text }}</span>
                    <template v-else>{{ part.text }}</template>
                  </template>
                </template>
              </span>
              <span class="sub">
                {{ itemSub(row.clip, showSource, locale) }}
                <i v-if="row.clip.ocrStatus === 'pending'" class="spin" aria-hidden="true"></i>
              </span>
            </span>
            <span class="time">{{ relativeTime(row.clip.createdAt, clockNow, locale) }}</span>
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
    <p v-if="totalClipsCount === 0">{{ t("emptyHistory", { shortcut: summonShortcut }) }}</p>
    <p v-else>{{ t("emptySearch") }}</p>
  </section>
</template>

<style scoped>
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
.list.empty {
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
.item:focus-visible {
  outline: none;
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
.title.mono {
  font-family: var(--font-mono);
  font-size: 12.5px;
}
.hit {
  background: var(--accent-soft);
  color: var(--accent);
  border-radius: 3px;
}
.sub {
  display: block;
  margin-top: 2px;
  color: var(--text-2);
  font-size: 11.5px;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}
.time {
  flex: none;
  align-self: flex-start;
  margin-top: 3px;
  color: var(--text-3);
  font-size: 11.5px;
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
</style>
