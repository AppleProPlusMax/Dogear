import { listen } from "@tauri-apps/api/event";
import { defineStore } from "pinia";
import { ref, watch } from "vue";
import {
  beginShortcutCapture,
  endShortcutCapture,
  getSettings,
  setGuideOpen,
  updateSettings,
  type AppLocale,
  type Settings,
  type SettingsPatch,
  type ThemePreference,
  type WindowPosition,
} from "../api";
import { applyLocale } from "../i18n";
import { errorMessage, isTauri } from "../utils/runtime";

const defaults: Settings = {
  summonShortcut: "Alt+V",
  captureShortcut: "Alt+C",
  launchAtLogin: false,
  pauseRecording: false,
  theme: "system",
  reduceTransparency: false,
  ocrAuto: true,
  autoHide: false,
  pinned: false,
  guideSeen: false,
  language: "zh-CN",
  ignoredApps: [],
  historyLimit: 200,
  showSource: true,
  windowPosition: "center",
};

export type ShortcutField = "summon" | "capture";

export function applyTheme(theme: string) {
  const root = document.documentElement;
  if (theme === "light" || theme === "dark") root.dataset.theme = theme;
  else delete root.dataset.theme;
}

export const useSettingsStore = defineStore("settings", () => {
  const settings = ref<Settings>({ ...defaults, ignoredApps: [] });
  const capturing = ref<ShortcutField | null>(null);
  const error = ref("");
  const guideOpen = ref(false);
  let loaded = false;
  let listening = false;
  let captureSession = 0;
  let committingCapture = false;
  let updateChain: Promise<void> = Promise.resolve();

  function applySettings(next: Settings) {
    settings.value = next;
    applyTheme(next.theme);
    applyLocale(next.language);
  }

  watch(guideOpen, (open) => {
    if (!isTauri()) return;
    void setGuideOpen(open).catch(() => {});
  });

  async function load() {
    if (!loaded) {
      try {
        applySettings(await getSettings());
        guideOpen.value = !settings.value.guideSeen;
        loaded = true;
      } catch (err) {
        error.value = errorMessage(err);
      }
    }
    if (!listening && isTauri()) {
      listening = true;
      const stops: (() => void)[] = [];
      try {
        stops.push(
          await listen<Settings>("settings-changed", (event) => {
            applySettings(event.payload);
          }),
        );
        stops.push(
          await listen("shortcut-capture-cancel", () => {
            captureSession += 1;
            capturing.value = null;
            error.value = "";
          }),
        );
      } catch (err) {
        for (const stop of stops) stop();
        listening = false;
        error.value = errorMessage(err);
      }
    }
  }

  function update(patchOrBuilder: SettingsPatch | ((current: Settings) => SettingsPatch | null)) {
    const run = async () => {
      const patch = typeof patchOrBuilder === "function" ? patchOrBuilder(settings.value) : patchOrBuilder;
      if (!patch) return;
      error.value = "";
      try {
        applySettings(await updateSettings(patch));
      } catch (err) {
        error.value = errorMessage(err);
        throw err;
      }
    };
    const task = updateChain.then(run, run);
    updateChain = task.then(
      () => {},
      () => {},
    );
    return task;
  }

  async function setLanguage(language: AppLocale) {
    if (settings.value.language === language) return;
    await update({ language });
  }

  async function setTheme(theme: ThemePreference) {
    if (settings.value.theme === theme) return;
    await update({ theme });
  }

  async function setWindowPosition(windowPosition: WindowPosition) {
    if (settings.value.windowPosition === windowPosition) return;
    await update({ windowPosition });
  }

  async function startCapture(field: ShortcutField) {
    if (committingCapture) return;
    const session = ++captureSession;
    error.value = "";
    capturing.value = field;
    if (!isTauri()) return;
    try {
      await beginShortcutCapture();
      if (session !== captureSession) return;
    } catch (err) {
      if (session === captureSession) {
        capturing.value = null;
        error.value = errorMessage(err);
      }
    }
  }

  async function commitCapture(shortcut: string) {
    const field = capturing.value;
    if (!field || committingCapture) return;
    const session = captureSession;
    committingCapture = true;
    const patch: SettingsPatch = field === "summon"
      ? { summonShortcut: shortcut }
      : { captureShortcut: shortcut };
    try {
      await update(patch);
      if (session === captureSession) {
        capturing.value = null;
        if (isTauri()) {
          try {
            await endShortcutCapture();
          } catch (err) {
            error.value = errorMessage(err);
            throw err;
          }
        }
      }
    } finally {
      committingCapture = false;
    }
  }

  async function cancelCapture() {
    captureSession += 1;
    capturing.value = null;
    error.value = "";
    if (!isTauri()) return;
    try {
      await endShortcutCapture();
    } catch (err) {
      error.value = errorMessage(err);
    }
  }

  async function finishGuide() {
    guideOpen.value = false;
    if (settings.value.guideSeen) return;
    try {
      await update({ guideSeen: true });
    } catch {
      // 这次先关掉。没写入成功时，下次启动还会再出现。
    }
  }

  function replayGuide() {
    guideOpen.value = true;
  }

  return {
    settings,
    capturing,
    error,
    guideOpen,
    load,
    update,
    setTheme,
    setWindowPosition,
    setLanguage,
    startCapture,
    commitCapture,
    cancelCapture,
    finishGuide,
    replayGuide,
  };
});
