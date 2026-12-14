<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref } from "vue";
import { getVersion } from "@tauri-apps/api/app";
import { checkUpdate, clearClips, openReleaseUrl, storageUsage, type UpdateInfo } from "../api";
import { useSettingsStore, type ShortcutField } from "../stores/settings";
import { useI18n } from "../composables/useI18n";
import type { AppLocale } from "../i18n";
import { errorMessage, isTauri } from "../utils/runtime";
import WindowControls from "../components/WindowControls.vue";

const MODIFIER_CODES = new Set([
  "ControlLeft",
  "ControlRight",
  "AltLeft",
  "AltRight",
  "ShiftLeft",
  "ShiftRight",
  "MetaLeft",
  "MetaRight",
  "OSLeft",
  "OSRight",
]);

const NAMED_CODES: Record<string, string> = {
  Space: "Space",
  Tab: "Tab",
  Enter: "Enter",
  Backspace: "Backspace",
  Delete: "Delete",
  Insert: "Insert",
  Home: "Home",
  End: "End",
  PageUp: "PageUp",
  PageDown: "PageDown",
  ArrowUp: "Up",
  ArrowDown: "Down",
  ArrowLeft: "Left",
  ArrowRight: "Right",
  Minus: "Minus",
  Equal: "Equal",
  BracketLeft: "BracketLeft",
  BracketRight: "BracketRight",
  Backslash: "Backslash",
  Semicolon: "Semicolon",
  Quote: "Quote",
  Comma: "Comma",
  Period: "Period",
  Slash: "Slash",
  Backquote: "Backquote",
};

const emit = defineEmits<{ back: [] }>();
const store = useSettingsStore();
const { t } = useI18n();
const version = ref("");
const ignoreDraft = ref("");
const clearArmed = ref(false);
const clearing = ref(false);
const clearDone = ref(false);
const clearError = ref("");
const storageTotal = ref<number | null>(null);
const storageKept = ref<number | null>(null);
const checkingUpdate = ref(false);
const updateInfo = ref<UpdateInfo | null>(null);
const updateError = ref("");
let clearTimer = 0;
let unmounted = false;

const clearNote = computed(() => clearError.value || (clearDone.value ? t("clearedKept") : ""));

const storageText = computed(() => {
  if (storageTotal.value === null || storageKept.value === null) return "";
  return t("storageUse", {
    total: formatBytes(storageTotal.value),
    kept: formatBytes(storageKept.value),
  });
});

function formatBytes(bytes: number) {
  if (bytes < 1024) return `${bytes} B`;
  const units = ["KB", "MB", "GB"];
  let size = bytes / 1024;
  let unit = 0;
  while (size >= 1024 && unit < units.length - 1) {
    size /= 1024;
    unit += 1;
  }
  const digits = size >= 10 ? 0 : 1;
  return `${size.toFixed(digits)} ${units[unit]}`;
}

async function loadStorage() {
  if (!isTauri()) return;
  try {
    const usage = await storageUsage();
    if (unmounted) return;
    storageTotal.value = usage.total;
    storageKept.value = usage.kept;
  } catch {
    if (unmounted) return;
    storageTotal.value = null;
    storageKept.value = null;
  }
}

const historySizes = [200, 500, 1000] as const;

const languages: { id: AppLocale; label: string }[] = [
  { id: "zh-CN", label: "简体中文" },
  { id: "en", label: "English" },
];

const themes = computed(() => [
  { id: "system" as const, label: t("themeSystem") },
  { id: "light" as const, label: t("themeLight") },
  { id: "dark" as const, label: t("themeDark") },
]);

const windowPositions = computed(() => [
  { id: "cursor" as const, label: t("posCursor") },
  { id: "center" as const, label: t("posCenter") },
  { id: "bottom-right" as const, label: t("posBottomRight") },
  { id: "remember" as const, label: t("posRemember") },
]);

const summonParts = computed(() => store.settings.summonShortcut.split("+"));
const captureParts = computed(() => store.settings.captureShortcut.split("+"));

function normalizeExeKey(name: string) {
  const trimmed = name.trim().toLowerCase();
  return trimmed.endsWith(".exe") ? trimmed : `${trimmed}.exe`;
}

function extractProcessName(raw: string): string | null {
  const trimmed = raw.trim().replace(/^["']+|["']+$/g, "");
  if (!trimmed) return null;
  const base = trimmed.split(/[\\/]/).pop()?.trim() ?? "";
  if (!base || /[\u0000-\u001f:*?"<>|\\/]/.test(base)) return null;
  const stem = base.toLowerCase().endsWith(".exe") ? base.slice(0, -4) : base;
  if (!stem.trim()) return null;
  return base;
}

async function addIgnore() {
  const raw = ignoreDraft.value.trim();
  if (!raw) return;
  const name = extractProcessName(raw);
  if (!name) {
    store.error = t("invalidAppName");
    return;
  }
  store.error = "";
  const key = normalizeExeKey(name);
  try {
    await store.update((cur) => {
      if (cur.ignoredApps.some((item) => normalizeExeKey(item) === key)) return null;
      return { ignoredApps: [...cur.ignoredApps, name] };
    });
    ignoreDraft.value = "";
  } catch {
    // 错误已写入 store.error
  }
}

function removeIgnore(name: string) {
  void store
    .update((cur) => {
      const next = cur.ignoredApps.filter((item) => item !== name);
      return next.length === cur.ignoredApps.length ? null : { ignoredApps: next };
    })
    .catch(() => {});
}

async function setHistoryLimit(limit: 200 | 500 | 1000) {
  if (store.settings.historyLimit === limit) return;
  try {
    await store.update({ historyLimit: limit });
    await loadStorage();
  } catch {
    // 错误已写入 store.error
  }
}

async function clearKept() {
  if (clearing.value) return;
  clearDone.value = false;
  clearError.value = "";
  if (!clearArmed.value) {
    clearArmed.value = true;
    window.clearTimeout(clearTimer);
    clearTimer = window.setTimeout(() => {
      clearArmed.value = false;
    }, 3000);
    return;
  }
  window.clearTimeout(clearTimer);
  clearArmed.value = false;
  clearing.value = true;
  try {
    await clearClips();
    if (unmounted) return;
    clearDone.value = true;
    await loadStorage();
  } catch (err) {
    if (!unmounted) clearError.value = errorMessage(err);
  } finally {
    clearing.value = false;
  }
}

function toggleCapture(field: ShortcutField) {
  if (store.capturing === field) {
    void store.cancelCapture();
    return;
  }
  void store.startCapture(field);
}

function parts(field: ShortcutField) {
  return field === "summon" ? summonParts.value : captureParts.value;
}

function tokenFromCode(code: string) {
  if (/^Key[A-Z]$/.test(code)) return code.slice(3);
  if (/^Digit[0-9]$/.test(code)) return code.slice(5);
  if (/^F\d{1,2}$/.test(code)) return code;
  if (code.startsWith("Numpad")) return code;
  return NAMED_CODES[code] ?? null;
}

async function onCaptureKey(event: KeyboardEvent) {
  if (!store.capturing) return;
  event.preventDefault();
  event.stopPropagation();
  if (event.repeat) return;
  if (event.key === "Escape" || event.code === "Escape") {
    await store.cancelCapture();
    return;
  }
  if (
    MODIFIER_CODES.has(event.code) ||
    event.key === "Control" ||
    event.key === "Alt" ||
    event.key === "AltGraph" ||
    event.key === "Shift" ||
    event.key === "Meta"
  ) {
    return;
  }
  const key = tokenFromCode(event.code);
  if (!key) {
    store.error = t("keyRejected");
    return;
  }
  const mods: string[] = [];
  if (event.ctrlKey) mods.push("Ctrl");
  if (event.altKey) mods.push("Alt");
  if (event.shiftKey) mods.push("Shift");
  if (event.metaKey) mods.push("Win");
  if (mods.length === 0) {
    store.error = t("needModifier");
    return;
  }
  try {
    await store.commitCapture([...mods, key].join("+"));
  } catch {
    // 错误已经写在 store.error 上，继续录制。
  }
}

async function runCheckUpdate() {
  if (checkingUpdate.value || !isTauri()) return;
  checkingUpdate.value = true;
  updateError.value = "";
  try {
    const info = await checkUpdate();
    if (!unmounted) updateInfo.value = info;
  } catch (err) {
    if (!unmounted) {
      updateInfo.value = null;
      updateError.value = errorMessage(err);
    }
  } finally {
    if (!unmounted) checkingUpdate.value = false;
  }
}

function openUpdateLink(url: string) {
  if (!isTauri()) return;
  updateError.value = "";
  void openReleaseUrl(url).catch((err) => {
    if (!unmounted) updateError.value = errorMessage(err);
  });
}

function openGuide() {
  store.replayGuide();
  emit("back");
}

function onWindowBlur() {
  if (store.capturing) void store.cancelCapture();
}

function toggle(field: "launchAtLogin" | "pauseRecording" | "reduceTransparency" | "ocrAuto" | "autoHide" | "showSource") {
  void store.update((cur) => ({ [field]: !cur[field] })).catch(() => {});
}

onMounted(() => {
  unmounted = false;
  store.error = "";
  window.addEventListener("keydown", onCaptureKey, true);
  window.addEventListener("blur", onWindowBlur);
  if (isTauri()) {
    void getVersion()
      .then((value) => {
        if (!unmounted) version.value = value;
      })
      .catch(() => {});
    void loadStorage();
  }
});

onUnmounted(() => {
  unmounted = true;
  store.error = "";
  window.removeEventListener("keydown", onCaptureKey, true);
  window.removeEventListener("blur", onWindowBlur);
  window.clearTimeout(clearTimer);
  if (store.capturing) void store.cancelCapture();
});
</script>

<template>
  <main class="panel">
    <header class="top" data-tauri-drag-region>
      <button type="button" class="back" @click="emit('back')">
        <svg viewBox="0 0 24 24" aria-hidden="true">
          <path d="M15 6l-6 6 6 6" />
        </svg>
        {{ t("back") }}
      </button>
      <h1>{{ t("settingsTitle") }}</h1>
      <span class="edge"><WindowControls /></span>
    </header>

    <p v-if="store.error" class="error" role="alert">{{ store.error }}</p>

    <div class="body">
      <section>
        <h2>{{ t("general") }}</h2>
        <div class="row">
          <div>
            <div class="label">{{ t("language") }}</div>
            <p>{{ t("languageHint") }}</p>
          </div>
          <div class="seg" role="radiogroup" :aria-label="t('language')">
            <button
              v-for="item in languages"
              :key="item.id"
              type="button"
              role="radio"
              :aria-checked="store.settings.language === item.id"
              :class="{ on: store.settings.language === item.id }"
              @click="store.setLanguage(item.id).catch(() => {})"
            >
              {{ item.label }}
            </button>
          </div>
        </div>
        <div class="row">
          <div>
            <div class="label">{{ t("launch") }}</div>
            <p>{{ t("launchHint") }}</p>
          </div>
          <button
            type="button"
            class="switch"
            role="switch"
            :aria-checked="store.settings.launchAtLogin"
            :aria-label="t('launch')"
            @click="toggle('launchAtLogin')"
          >
            <span></span>
          </button>
        </div>
        <div class="row">
          <div>
            <div class="label">{{ t("autoHide") }}</div>
            <p>{{ t("autoHideHint") }}</p>
          </div>
          <button
            type="button"
            class="switch"
            role="switch"
            :aria-checked="store.settings.autoHide"
            :aria-label="t('autoHide')"
            @click="toggle('autoHide')"
          >
            <span></span>
          </button>
        </div>
        <div class="row">
          <div>
            <div class="label">{{ t("windowPosition") }}</div>
            <p>{{ t("windowPositionHint") }}</p>
          </div>
          <div class="seg" role="radiogroup" :aria-label="t('windowPosition')">
            <button
              v-for="item in windowPositions"
              :key="item.id"
              type="button"
              role="radio"
              :aria-checked="store.settings.windowPosition === item.id"
              :class="{ on: store.settings.windowPosition === item.id }"
              @click="store.setWindowPosition(item.id).catch(() => {})"
            >
              {{ item.label }}
            </button>
          </div>
        </div>
        <div class="row">
          <div>
            <div class="label">{{ t("guide") }}</div>
            <p>{{ t("guideHint") }}</p>
          </div>
          <button type="button" class="text" @click="openGuide()">{{ t("guideAgain") }}</button>
        </div>
      </section>

      <section>
        <h2>{{ t("shortcuts") }}</h2>
        <div class="row">
          <div>
            <div class="label">{{ t("summon") }}</div>
            <p>{{ t("summonHint") }}</p>
          </div>
          <div class="control">
            <span class="keys">
              <kbd v-for="part in parts('summon')" :key="part">{{ part }}</kbd>
            </span>
            <button type="button" class="text" @click="toggleCapture('summon')">
              {{ store.capturing === "summon" ? t("pressKeys") : t("change") }}
            </button>
          </div>
        </div>
        <p v-if="store.capturing === 'summon'" class="capture-hint">{{ t("captureHintKeys") }}</p>

        <div class="row">
          <div>
            <div class="label">{{ t("capture") }}</div>
            <p>{{ t("captureHint") }}</p>
          </div>
          <div class="control">
            <span class="keys">
              <kbd v-for="part in parts('capture')" :key="part">{{ part }}</kbd>
            </span>
            <button type="button" class="text" @click="toggleCapture('capture')">
              {{ store.capturing === "capture" ? t("pressKeys") : t("change") }}
            </button>
          </div>
        </div>
        <p v-if="store.capturing === 'capture'" class="capture-hint">{{ t("captureHintKeys") }}</p>
      </section>

      <section>
        <h2>{{ t("history") }}</h2>
        <div class="row">
          <div>
            <div class="label">{{ t("pause") }}</div>
            <p>{{ t("pauseHint") }}</p>
          </div>
          <button
            type="button"
            class="switch"
            role="switch"
            :aria-checked="store.settings.pauseRecording"
            :aria-label="t('pause')"
            @click="toggle('pauseRecording')"
          >
            <span></span>
          </button>
        </div>

        <div class="row">
          <div>
            <div class="label">{{ t("showSource") }}</div>
            <p>{{ t("showSourceHint") }}</p>
          </div>
          <button
            type="button"
            class="switch"
            role="switch"
            :aria-checked="store.settings.showSource"
            :aria-label="t('showSource')"
            @click="toggle('showSource')"
          >
            <span></span>
          </button>
        </div>

        <div class="ignore">
          <div class="label">{{ t("ignoredApps") }}</div>
          <p>{{ t("ignoredAppsHint") }}</p>
          <div v-if="store.settings.ignoredApps.length" class="chips">
            <span v-for="name in store.settings.ignoredApps" :key="name" class="chip">
              {{ name }}
              <button type="button" :aria-label="t('removeApp', { name })" @click="removeIgnore(name)">×</button>
            </span>
          </div>
          <form class="add" @submit.prevent="addIgnore">
            <input v-model="ignoreDraft" :placeholder="t('ignoredPlaceholder')" :aria-label="t('ignoredApps')" />
            <button type="submit" class="text">{{ t("addApp") }}</button>
          </form>
        </div>

        <div class="row">
          <div>
            <div class="label">{{ t("historyLimit") }}</div>
            <p>{{ t("historyLimitHint") }}</p>
          </div>
          <div class="seg" role="radiogroup" :aria-label="t('historyLimit')">
            <button
              v-for="size in historySizes"
              :key="size"
              type="button"
              role="radio"
              :aria-checked="store.settings.historyLimit === size"
              :class="{ on: store.settings.historyLimit === size }"
              @click="setHistoryLimit(size)"
            >
              {{ size }}
            </button>
          </div>
        </div>

        <div class="row">
          <div>
            <div class="label">{{ t("clearKept") }}</div>
            <p v-if="storageText">{{ storageText }}</p>
            <p>{{ clearNote || t("clearKeptHint") }}</p>
          </div>
          <button type="button" class="text danger" :disabled="clearing" @click="clearKept()">
            {{ clearArmed ? t("confirmClear") : t("clearAll") }}
          </button>
        </div>
      </section>

      <section>
        <h2>{{ t("appearance") }}</h2>
        <div class="row">
          <div>
            <div class="label">{{ t("theme") }}</div>
            <p>{{ t("themeHint") }}</p>
          </div>
          <div class="seg" role="radiogroup" :aria-label="t('theme')">
            <button
              v-for="item in themes"
              :key="item.id"
              type="button"
              role="radio"
              :aria-checked="store.settings.theme === item.id"
              :class="{ on: store.settings.theme === item.id }"
              @click="store.setTheme(item.id).catch(() => {})"
            >
              {{ item.label }}
            </button>
          </div>
        </div>
        <div class="row">
          <div>
            <div class="label">{{ t("reduceTransparency") }}</div>
            <p>{{ t("reduceTransparencyHint") }}</p>
          </div>
          <button
            type="button"
            class="switch"
            role="switch"
            :aria-checked="store.settings.reduceTransparency"
            :aria-label="t('reduceTransparency')"
            @click="toggle('reduceTransparency')"
          >
            <span></span>
          </button>
        </div>
      </section>

      <section>
        <h2>{{ t("recognition") }}</h2>
        <div class="row">
          <div>
            <div class="label">{{ t("ocrAuto") }}</div>
            <p>{{ t("ocrAutoHint") }}</p>
          </div>
          <button
            type="button"
            class="switch"
            role="switch"
            :aria-checked="store.settings.ocrAuto"
            :aria-label="t('ocrAuto')"
            @click="toggle('ocrAuto')"
          >
            <span></span>
          </button>
        </div>
      </section>

      <section>
        <h2>{{ t("about") }}</h2>
        <div class="row">
          <div>
            <div class="label">{{ t("checkUpdate") }}</div>
            <p v-if="updateError" class="update-error" role="alert">{{ updateError }}</p>
            <p v-else-if="updateInfo?.hasUpdate" class="update-ready" role="status">
              {{ t("updateAvailable", { version: updateInfo.latestVersion }) }}
            </p>
            <p v-else-if="updateInfo" role="status">
              {{ t("upToDate", { version: updateInfo.currentVersion }) }}
            </p>
            <p v-else>{{ t("checkUpdateHint") }}</p>
          </div>
          <div class="control">
            <button
              v-if="updateInfo?.hasUpdate && updateInfo.downloadUrl"
              type="button"
              class="text accent"
              @click="openUpdateLink(updateInfo.downloadUrl)"
            >
              {{ t("downloadUpdate") }}
            </button>
            <button
              v-if="updateInfo?.hasUpdate"
              type="button"
              class="text"
              @click="openUpdateLink(updateInfo.releaseUrl)"
            >
              {{ t("openRelease") }}
            </button>
            <button
              type="button"
              class="text"
              :disabled="checkingUpdate"
              @click="runCheckUpdate()"
            >
              {{ checkingUpdate ? t("checkingUpdate") : updateInfo ? t("checkAgain") : t("checkUpdate") }}
            </button>
          </div>
        </div>
        <pre v-if="updateInfo?.hasUpdate && updateInfo.notes" class="release-notes">{{ updateInfo.notes }}</pre>
      </section>

      <p v-if="version" class="version">{{ t("version", { version }) }}</p>
    </div>
  </main>
</template>

<style scoped>
.panel {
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
.top {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 14px 16px 8px;
  cursor: grab;
}
.top h1 {
  margin: 0;
  flex: 1;
  pointer-events: none;
  font-size: 20px;
  line-height: 28px;
  font-weight: 600;
  letter-spacing: -0.02em;
}
.edge {
  margin-left: auto;
  display: flex;
}
.back,
.text,
.seg button,
.switch {
  -webkit-app-region: no-drag;
  app-region: no-drag;
  cursor: pointer;
  font: inherit;
}
.back {
  display: flex;
  align-items: center;
  gap: 2px;
  height: 32px;
  padding: 0 8px 0 4px;
  border: 0;
  border-radius: var(--r-ctl);
  background: transparent;
  color: var(--text-2);
}
.back:hover,
.text:not(:disabled):hover {
  background: var(--fill);
  color: var(--text);
}
.back svg {
  width: 16px;
  height: 16px;
  stroke: currentColor;
  fill: none;
  stroke-width: 1.8;
  stroke-linecap: round;
  stroke-linejoin: round;
}
.body {
  flex: 1;
  min-height: 0;
  display: flex;
  flex-direction: column;
  overflow: auto;
  padding: 8px 20px 20px;
}
section {
  flex: none;
}
section + section {
  margin-top: 18px;
}
h2 {
  margin: 0 0 6px;
  font-size: 12px;
  font-weight: 650;
  letter-spacing: 0.04em;
  color: var(--text-3);
}
.row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 16px;
  min-height: 58px;
  padding: 8px 0;
  border-top: 1px solid var(--sep);
}
.row:first-of-type {
  border-top: 0;
}
.ignore {
  display: flex;
  flex-direction: column;
  align-items: stretch;
  gap: 8px;
  padding: 10px 0 12px;
  border-top: 1px solid var(--sep);
}
.ignore p {
  margin: 0;
  color: var(--text-2);
  font-size: 12px;
}
.chips {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
}
.chip {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  height: 26px;
  padding: 0 4px 0 8px;
  border-radius: 8px;
  background: var(--fill);
  color: var(--text);
  font-size: 12px;
}
.chip button {
  -webkit-app-region: no-drag;
  app-region: no-drag;
  width: 18px;
  height: 18px;
  padding: 0;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  border: 0;
  border-radius: 5px;
  background: transparent;
  color: var(--text-2);
  font: inherit;
  line-height: 1;
  cursor: pointer;
}
.chip button:hover {
  background: var(--fill-2);
  color: var(--danger);
}
.add {
  display: flex;
  gap: 8px;
}
.add input {
  -webkit-app-region: no-drag;
  app-region: no-drag;
  flex: 1;
  min-width: 0;
  height: 28px;
  padding: 0 10px;
  border: 1px solid var(--sep);
  border-radius: var(--r-ctl);
  background: var(--fill);
  color: var(--text);
  font: inherit;
  font-size: 13px;
  outline: none;
}
.add input::placeholder {
  color: var(--text-3);
}
.add input:focus-visible {
  border-color: var(--accent);
  box-shadow: 0 0 0 2px var(--accent-ring);
}
.label {
  font-size: 14px;
  font-weight: 600;
}
.row p,
.capture-hint,
.error {
  margin: 2px 0 0;
  color: var(--text-2);
  font-size: 12px;
}
.control {
  display: flex;
  align-items: center;
  gap: 8px;
  flex: none;
}
.keys {
  display: flex;
  gap: 4px;
}
kbd {
  font-family: var(--font-ui);
  font-size: 11px;
  font-weight: 600;
  line-height: 20px;
  padding: 0 6px;
  border-radius: 6px;
  background: var(--kbd-bg);
  border: 1px solid var(--kbd-border);
  color: var(--text);
}
.text {
  height: 28px;
  padding: 0 10px;
  border: 0;
  border-radius: var(--r-ctl);
  background: var(--fill);
  color: var(--text);
}
.text.danger {
  color: var(--danger);
}
.text.accent {
  background: var(--accent-soft);
  color: var(--accent);
  font-weight: 600;
}
.text:disabled {
  opacity: 0.6;
  cursor: default;
}
.row p.update-error {
  color: var(--danger);
}
.row p.update-ready {
  color: var(--accent);
  font-weight: 500;
}
.release-notes {
  margin: 0 0 12px;
  padding: 10px 12px;
  border-radius: var(--r-ctl);
  border: 1px solid var(--sep);
  background: var(--fill);
  color: var(--text-2);
  font-family: var(--font-ui);
  font-size: 12px;
  line-height: 1.55;
  white-space: pre-wrap;
  overflow-wrap: break-word;
  max-height: 160px;
  overflow-y: auto;
}
.seg {
  display: inline-flex;
  padding: 3px;
  border-radius: 11px;
  background: var(--fill);
  flex: none;
}
.seg button {
  height: 28px;
  padding: 0 10px;
  border: 0;
  border-radius: 8px;
  background: transparent;
  color: var(--text-2);
}
.seg button.on {
  background: var(--seg-thumb);
  color: var(--text);
  box-shadow: var(--seg-shadow);
}
.switch {
  width: 40px;
  height: 24px;
  padding: 3px;
  border: 0;
  border-radius: 999px;
  background: var(--fill);
  flex: none;
}
.switch span {
  display: block;
  width: 18px;
  height: 18px;
  border-radius: 50%;
  background: var(--text-3);
  transform: translateX(0);
  transition: transform 160ms var(--ease);
}
.switch[aria-checked="true"] {
  background: var(--accent-soft);
}
.switch[aria-checked="true"] span {
  background: var(--accent);
  transform: translateX(16px);
}
.error {
  flex: none;
  margin: 0 20px 8px;
  padding: 8px 10px;
  border-radius: var(--r-ctl);
  background: color-mix(in srgb, var(--danger) 12%, transparent);
  color: var(--danger);
  font-size: 12.5px;
}
.version {
  flex: none;
  margin: auto 0 0;
  padding-top: 28px;
  text-align: center;
  color: var(--text-3);
  font-size: 12px;
}
</style>
