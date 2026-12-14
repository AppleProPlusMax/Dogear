import { computed } from "vue";
import { normalizeLocale, translate, type MessageKey } from "../i18n";
import { useSettingsStore } from "../stores/settings";

export function useI18n() {
  const store = useSettingsStore();
  const locale = computed(() => normalizeLocale(store.settings.language));
  function t(key: MessageKey, vars?: Record<string, string | number>) {
    return translate(locale.value, key, vars);
  }
  return { t, locale };
}
