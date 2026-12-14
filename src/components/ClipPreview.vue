<script setup lang="ts">
import { computed, onUnmounted, ref, watch } from "vue";
import { clipColors, previewCode, type Clip, type CodeView, type FoundColor } from "../api";
import {
  imageSize,
  kindLabel,
  lineCount,
  ocrLabel,
  paintWithClasses,
  relativeTime,
  setLru,
  shownSource,
} from "../clipFormat";
import { useI18n } from "../composables/useI18n";
import { toPaintMode } from "../richText";

const PREVIEW_CACHE_LIMIT = 64;
const COLOR_CACHE_LIMIT = 64;

const props = defineProps<{
  clip: Clip | null;
  imageSrc: string;
  queryLower: string;
  showSource: boolean;
  clockNow: number;
  notice: string;
  codeView: CodeView;
}>();

const emit = defineEmits<{
  "select-code-view": [mode: CodeView];
  "toggle-favorite": [event: MouseEvent];
  delete: [event: MouseEvent];
  copy: [asText: boolean, event: MouseEvent];
  paste: [asText: boolean, event: MouseEvent];
  "open-link": [event: MouseEvent];
  recognize: [event: MouseEvent];
  "open-image": [];
  "copy-color": [rgb: string, event: MouseEvent];
}>();

const { t, locale } = useI18n();

const codeModes = computed(() => [
  { id: "pretty" as const, label: t("pretty") },
  { id: "compact" as const, label: t("compact") },
  { id: "raw" as const, label: t("raw") },
]);

const shownCode = ref("");
const colors = ref<FoundColor[]>([]);
const codePreviewCache = new Map<string, string>();
const colorCache = new Map<number, { content: string; colors: FoundColor[] }>();
let previewToken = 0;
let colorToken = 0;
let disposed = false;

onUnmounted(() => {
  disposed = true;
});

const currentSource = computed(() =>
  props.clip ? shownSource(props.clip.sourceApp, props.showSource) : "",
);

const currentText = computed(() => {
  const clip = props.clip;
  if (!clip) return "";
  return clip.kind === "image" ? clip.ocrText ?? "" : clip.content;
});

const displayContent = computed(() => {
  const clip = props.clip;
  if (!clip) return "";
  if (clip.kind === "code" && props.codeView !== "raw") return shownCode.value || clip.content;
  return clip.content;
});

const displayLineCount = computed(() => lineCount(displayContent.value));

const previewParts = computed(() => {
  const clip = props.clip;
  if (!clip) return [];
  const text = clip.kind === "image" ? currentText.value : displayContent.value;
  const mode = clip.kind === "image" ? "plain" : toPaintMode(clip.language);
  return paintWithClasses(text, mode, props.queryLower);
});

watch(
  [() => props.clip?.id, () => props.clip?.content, () => props.codeView],
  async () => {
    const clip = props.clip;
    const token = ++previewToken;
    if (!clip || clip.kind !== "code" || props.codeView === "raw") {
      shownCode.value = clip?.kind === "code" ? clip.content : "";
      return;
    }
    const cacheKey = `${clip.id}:${props.codeView}:${clip.content.length}`;
    const cached = codePreviewCache.get(cacheKey);
    if (cached !== undefined) {
      setLru(codePreviewCache, cacheKey, cached, PREVIEW_CACHE_LIMIT);
      shownCode.value = cached;
      return;
    }
    shownCode.value = "";
    try {
      const text = await previewCode(clip.id, props.codeView);
      if (disposed) return;
      setLru(codePreviewCache, cacheKey, text, PREVIEW_CACHE_LIMIT);
      if (token === previewToken) shownCode.value = text;
    } catch {
      if (!disposed && token === previewToken) shownCode.value = clip.content;
    }
  },
  { immediate: true },
);

watch(
  [() => props.clip?.id, () => props.clip?.kind, () => props.clip?.content],
  async () => {
    const clip = props.clip;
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
      if (disposed) return;
      setLru(colorCache, clip.id, { content: clip.content, colors: found }, COLOR_CACHE_LIMIT);
      if (token === colorToken) colors.value = found;
    } catch {
      if (!disposed && token === colorToken) colors.value = [];
    }
  },
  { immediate: true },
);

function dropCache(id: number) {
  colorCache.delete(id);
  const prefix = `${id}:`;
  for (const key of codePreviewCache.keys()) {
    if (key.startsWith(prefix)) codePreviewCache.delete(key);
  }
}

function pruneCache(validIds: Set<number>) {
  for (const id of [...colorCache.keys()]) {
    if (!validIds.has(id)) colorCache.delete(id);
  }
  for (const key of [...codePreviewCache.keys()]) {
    const id = Number(key.slice(0, key.indexOf(":")));
    if (!validIds.has(id)) codePreviewCache.delete(key);
  }
}

defineExpose({
  dropCache,
  pruneCache,
});
</script>

<template>
  <section v-if="clip" class="preview">
    <div class="ph">
      <div>
        <div class="name">{{ kindLabel(clip, locale) }}</div>
        <div v-if="currentSource" class="source">{{ currentSource }}</div>
      </div>
      <div class="ph-actions">
        <button
          type="button"
          class="icon"
          :class="{ on: clip.pinned }"
          :aria-pressed="clip.pinned"
          :aria-label="clip.pinned ? t('unfavorite') : t('favorite')"
          :title="clip.pinned ? t('unfavorite') : t('favorite')"
          @click="emit('toggle-favorite', $event)"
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
          @click="emit('delete', $event)"
        >
          <svg viewBox="0 0 24 24" aria-hidden="true">
            <path d="M4 7h16" />
            <path d="M9 7V5a1 1 0 0 1 1-1h4a1 1 0 0 1 1 1v2" />
            <path d="M8 7l1 13h6l1-13" />
          </svg>
          {{ t("removeItem") }}
        </button>
        <div class="when">{{ relativeTime(clip.createdAt, clockNow, locale) }}</div>
      </div>
    </div>

    <template v-if="clip.kind === 'image'">
      <div class="actions">
        <button type="button" class="btn" @click="emit('copy', false, $event)">{{ t("copyImage") }}</button>
        <button
          type="button"
          class="btn"
          :disabled="clip.ocrStatus !== 'done'"
          @click="emit('copy', true, $event)"
        >
          {{ t("copyText") }}
        </button>
        <button type="button" class="btn pri" @click="emit('paste', false, $event)">{{ t("paste") }}</button>
      </div>
      <div class="shotbox">
        <button
          v-if="imageSrc"
          type="button"
          class="shotbtn"
          :aria-label="t('viewImage')"
          :title="t('viewImageHint')"
          @click.stop="emit('open-image')"
        >
          <img :src="imageSrc" :alt="imageSize(clip, locale)" draggable="false" />
        </button>
        <p v-else>{{ t("loadingImage") }}</p>
      </div>
      <div class="ocr" :class="{ filled: currentText }">
        <div class="ocr-head">
          <span :class="{ ok: clip.ocrStatus === 'done' }">
            {{ ocrLabel(clip, locale) }}
            <template v-if="clip.ocrStatus === 'done' && clip.ocrLang">
              · {{ clip.ocrLang }}
            </template>
          </span>
          <button
            type="button"
            :class="clip.ocrStatus === 'none' ? 'btn pri prompt' : 'link'"
            :disabled="clip.ocrStatus === 'pending'"
            @click="emit('recognize', $event)"
          >
            {{ clip.ocrStatus === "none" ? t("recognize") : t("recognizeAgain") }}
          </button>
        </div>
        <div v-if="currentText" class="card">
          <template v-for="(part, index) in previewParts" :key="index">
            <span v-if="part.cls" :class="part.cls">{{ part.text }}</span>
            <template v-else>{{ part.text }}</template>
          </template>
        </div>
      </div>
      <div class="facts">
        <span><b>{{ clip.width ?? 0 }}</b> × <b>{{ clip.height ?? 0 }}</b> {{ t("pixels") }}</span>
        <i></i>
        <span><b>{{ currentText.length }}</b> {{ t("chars") }}</span>
      </div>
    </template>

    <template v-else>
      <div class="actions" :class="{ 'with-switch': clip.kind === 'code' }">
        <div v-if="clip.kind === 'code'" class="seg mini" role="tablist" :aria-label="t('codeView')">
          <button
            v-for="mode in codeModes"
            :key="mode.id"
            type="button"
            role="tab"
            :class="{ on: codeView === mode.id }"
            :aria-selected="codeView === mode.id"
            :aria-label="mode.label"
            @click="emit('select-code-view', mode.id)"
          >
            {{ mode.label }}
          </button>
        </div>
        <button v-if="clip.kind === 'link'" type="button" class="btn" @click="emit('open-link', $event)">{{ t("open") }}</button>
        <button type="button" class="btn" @click="emit('copy', false, $event)">{{ t("copy") }}</button>
        <button type="button" class="btn pri" @click="emit('paste', false, $event)">{{ t("paste") }}</button>
      </div>
      <div class="card" :class="{ mono: clip.kind !== 'text' }">
        <template v-for="(part, index) in previewParts" :key="index">
          <span v-if="part.cls" :class="part.cls">{{ part.text }}</span>
          <template v-else>{{ part.text }}</template>
        </template>
      </div>
      <div class="facts">
        <span><b>{{ displayLineCount }}</b> {{ t("lines") }}</span>
        <i></i>
        <span><b>{{ displayContent.length }}</b> {{ t("chars") }}</span>
      </div>
      <div
        v-if="(clip.kind === 'text' || clip.kind === 'code') && colors.length"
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
          <button type="button" class="btn" @click="emit('copy-color', color.rgb, $event)">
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
</template>

<style scoped>
.preview {
  min-width: 0;
  min-height: 0;
  overflow: hidden;
  padding: 18px 20px 12px;
  display: flex;
  flex-direction: column;
  gap: 12px;
}
.preview.quiet {
  align-items: center;
  justify-content: center;
  color: var(--text-2);
  padding: 24px;
  text-align: center;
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
.when,
.facts {
  color: var(--text-3);
  font-size: 11.5px;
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
  cursor: pointer;
}
.seg button:focus-visible {
  outline: none;
}
.seg button.on {
  background: var(--seg-thumb);
  color: var(--text);
  box-shadow: var(--seg-shadow);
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
.link:disabled {
  color: var(--text-3);
  cursor: default;
}
.preview > .card {
  min-height: 96px;
}
.card {
  flex: 1;
  min-height: 0;
  overflow: auto;
  white-space: pre-wrap;
  overflow-wrap: anywhere;
  background: var(--card);
  border: 1px solid var(--card-border);
  border-radius: var(--r-card);
  padding: 14px 16px;
  line-height: 1.7;
}
.card.mono {
  font-family: var(--font-mono);
  font-size: 12.5px;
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
@media (max-width: 720px) {
  .preview {
    padding: 14px 16px 12px;
  }
  .swatch {
    width: 48px;
    height: 48px;
    border-radius: 12px;
  }
}
</style>
