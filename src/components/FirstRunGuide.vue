<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref } from "vue";
import { useSettingsStore } from "../stores/settings";

import { useI18n } from "../composables/useI18n";

const settings = useSettingsStore();
const { t } = useI18n();
const index = ref(0);
const sheetEl = ref<HTMLElement | null>(null);
const nextBtn = ref<HTMLButtonElement | null>(null);

const steps = computed(() => {
  const summon = settings.settings.summonShortcut;
  const capture = settings.settings.captureShortcut;
  return [
    {
      title: t("guide1Title"),
      copy: t("guide1Copy"),
      keys: [] as string[],
    },
    {
      title: t("guide2Title", { shortcut: summon }),
      copy: t("guide2Copy", { shortcut: summon }),
      keys: [summon],
    },
    {
      title: t("guide3Title"),
      copy: t("guide3Copy", { shortcut: capture }),
      keys: ["Enter", capture],
    },
  ];
});

const step = computed(() => steps.value[index.value] ?? steps.value[0]);
const last = computed(() => index.value >= steps.value.length - 1);

function parts(shortcut: string) {
  return shortcut.split("+").filter(Boolean);
}

function next() {
  if (last.value) {
    void settings.finishGuide();
    return;
  }
  index.value += 1;
}

function skip() {
  void settings.finishGuide();
}

function onGuideKey(event: KeyboardEvent) {
  if (event.key === "Escape") {
    event.preventDefault();
    event.stopPropagation();
    skip();
  } else if (event.key === "Tab") {
    const sheet = sheetEl.value;
    if (!sheet) return;
    const focusables = Array.from(sheet.querySelectorAll<HTMLElement>("button:not([disabled])"));
    if (focusables.length === 0) return;
    event.preventDefault();
    event.stopPropagation();
    const active = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    const currentIndex = active ? focusables.indexOf(active) : -1;
    const nextIndex =
      currentIndex < 0
        ? event.shiftKey
          ? focusables.length - 1
          : 0
        : (currentIndex + (event.shiftKey ? -1 : 1) + focusables.length) % focusables.length;
    focusables[nextIndex].focus();
  } else if (event.key === "ArrowRight" && !last.value) {
    event.preventDefault();
    index.value += 1;
  } else if (event.key === "ArrowLeft" && index.value > 0) {
    event.preventDefault();
    index.value -= 1;
  }
}

onMounted(() => {
  nextBtn.value?.focus();
  window.addEventListener("keydown", onGuideKey, true);
});

onUnmounted(() => {
  window.removeEventListener("keydown", onGuideKey, true);
});
</script>

<template>
  <div class="scrim">
    <div ref="sheetEl" class="sheet" role="dialog" aria-modal="true" aria-labelledby="guide-title">
      <p class="kicker">{{ index + 1 }} / {{ steps.length }}</p>
      <h2 id="guide-title">{{ step.title }}</h2>
      <p class="copy">{{ step.copy }}</p>
      <div v-if="step.keys.length" class="keys">
        <span v-for="shortcut in step.keys" :key="shortcut" class="chip">
          <template v-for="(part, partIndex) in parts(shortcut)" :key="`${shortcut}-${part}`">
            <span v-if="partIndex > 0" class="plus">+</span>
            <kbd>{{ part }}</kbd>
          </template>
        </span>
      </div>
      <div class="dots" role="tablist" :aria-label="t('guideSteps')">
        <button
          v-for="(_, dot) in steps"
          :key="dot"
          type="button"
          role="tab"
          :aria-selected="dot === index"
          :aria-label="t('guideStep', { n: dot + 1 })"
          @click="index = dot"
        >
          {{ dot + 1 }}
        </button>
      </div>
      <div class="actions">
        <button type="button" @click="skip">{{ t("skip") }}</button>
        <button ref="nextBtn" type="button" class="pri" @click="next">{{ last ? t("start") : t("next") }}</button>
      </div>
    </div>
  </div>
</template>

<style scoped>
.scrim {
  position: absolute;
  inset: 0;
  z-index: 2;
  display: flex;
  align-items: flex-end;
  justify-content: center;
  padding: 16px;
  background: var(--scrim);
  -webkit-app-region: no-drag;
  app-region: no-drag;
}
.sheet {
  width: min(100%, 420px);
  padding: 16px 16px 12px;
  border-radius: var(--r-card);
  background: var(--panel-solid);
  border: 1px solid var(--sep);
  color: var(--text);
}
.kicker {
  margin: 0 0 4px;
  font-size: 12px;
  color: var(--accent);
}
h2 {
  margin: 0 0 8px;
  font-size: 20px;
  line-height: 28px;
  font-weight: 600;
  letter-spacing: -0.02em;
}
.copy {
  margin: 0;
  color: var(--text-2);
}
.keys {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
  margin-top: 12px;
}
.keys .chip {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  min-height: 28px;
  padding: 0 8px;
  border-radius: var(--r-ctl);
  background: var(--fill);
}
.plus {
  color: var(--text-3);
}
kbd {
  font-family: inherit;
  font-size: 12px;
}
.dots {
  display: flex;
  gap: 6px;
  margin-top: 14px;
}
.dots button,
.actions button {
  border: 0;
  background: transparent;
  color: var(--text-3);
  font: inherit;
  cursor: pointer;
}
.dots button {
  width: 28px;
  height: 28px;
  border-radius: 999px;
}
.dots button:hover {
  background: var(--fill);
  color: var(--text);
}
.dots button[aria-selected="true"] {
  background: var(--accent-soft);
  color: var(--accent);
}
.actions {
  display: flex;
  justify-content: flex-end;
  gap: 8px;
  margin-top: 8px;
}
.actions button {
  min-height: 32px;
  padding: 0 12px;
  border-radius: var(--r-ctl);
  color: var(--text-2);
}
.actions button:hover {
  background: var(--fill);
  color: var(--text);
}
.actions .pri {
  background: var(--accent);
  color: var(--on-accent);
}
.actions .pri:hover {
  background: color-mix(in srgb, var(--accent) 88%, var(--text));
  color: var(--on-accent);
}
</style>
