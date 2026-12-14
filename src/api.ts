import { invoke } from "@tauri-apps/api/core";
import type { AppLocale } from "./i18n";

export type { AppLocale };
export type ClipKind = "text" | "link" | "code" | "image";
export type OcrStatus = "none" | "pending" | "done" | "empty" | "failed";
export type CodeView = "pretty" | "compact" | "raw";

export interface Clip {
  id: number;
  content: string;
  createdAt: number;
  kind: ClipKind;
  language: string | null;
  width: number | null;
  height: number | null;
  ocrStatus: OcrStatus;
  ocrText: string | null;
  ocrLang: string | null;
  pinned: boolean;
  sourceApp: string | null;
}

export interface ClipStep {
  clip: Clip;
  removedIds: number[];
}

export interface ClipsChanged {
  steps: ClipStep[];
}

export interface OcrUpdate {
  id: number;
  ocrStatus: OcrStatus;
  ocrText: string | null;
  ocrLang: string | null;
}

export interface EffectState {
  effect: string;
  transparencyEnabled: boolean;
  highContrast: boolean;
  windowsBuild: number;
  detail: string;
}

export function listClips(): Promise<Clip[]> {
  return invoke("list_clips");
}

export function pasteClip(id: number, asText = false, view: CodeView = "raw"): Promise<void> {
  return invoke("paste_clip", { id, asText, view });
}

export function copyClip(id: number, asText = false, view: CodeView = "raw"): Promise<void> {
  return invoke("copy_clip", { id, asText, view });
}

export function previewCode(id: number, view: CodeView): Promise<string> {
  return invoke("preview_code", { id, view });
}

export interface FoundColor {
  hex: string;
  rgb: string;
  hsl: string;
}

export function clipColors(id: number): Promise<FoundColor[]> {
  return invoke("clip_colors", { id });
}

export function clearClips(): Promise<void> {
  return invoke("clear_clips");
}

export function deleteClip(id: number): Promise<void> {
  return invoke("delete_clip", { id });
}

export function toggleClipPin(id: number): Promise<boolean> {
  return invoke("toggle_clip_pin", { id });
}

export function copyPlain(text: string): Promise<void> {
  return invoke("copy_plain", { text });
}

export function openLink(id: number): Promise<void> {
  return invoke("open_link", { id });
}

export function clipImage(id: number): Promise<string> {
  return invoke("clip_image", { id });
}

export function clipThumb(id: number): Promise<string> {
  return invoke("clip_thumb", { id });
}

export function retryOcr(id: number): Promise<void> {
  return invoke("retry_ocr", { id });
}

export interface StorageUsage {
  total: number;
  kept: number;
}

export function storageUsage(): Promise<StorageUsage> {
  return invoke("storage_usage");
}

export function startCapture(): Promise<void> {
  return invoke("start_capture");
}

export function hidePanel(): Promise<void> {
  return invoke("hide_panel");
}

export function setGuideOpen(open: boolean): Promise<void> {
  return invoke("set_guide_open", { open });
}

export function setImageViewer(open: boolean): Promise<void> {
  return invoke("set_image_viewer", { open });
}

export function setSettingsOpen(open: boolean): Promise<void> {
  return invoke("set_settings_open", { open });
}

export function setSearchNonempty(value: boolean): Promise<void> {
  return invoke("set_search_nonempty", { value });
}

export function minimizePanel(): Promise<void> {
  return invoke("minimize_panel");
}

export function armWindowDrag(): Promise<void> {
  return invoke("arm_window_drag");
}

export function getEffectState(): Promise<EffectState> {
  return invoke("get_effect_state");
}

export type ThemePreference = "system" | "light" | "dark";
export type WindowPosition = "cursor" | "center" | "bottom-right" | "remember";

export interface Settings {
  summonShortcut: string;
  captureShortcut: string;
  launchAtLogin: boolean;
  pauseRecording: boolean;
  theme: ThemePreference;
  reduceTransparency: boolean;
  ocrAuto: boolean;
  autoHide: boolean;
  pinned: boolean;
  guideSeen: boolean;
  language: AppLocale;
  ignoredApps: string[];
  historyLimit: 200 | 500 | 1000;
  showSource: boolean;
  windowPosition: WindowPosition;
}

export type SettingsPatch = Partial<Settings>;

export function getSettings(): Promise<Settings> {
  return invoke("get_settings");
}

export function updateSettings(patch: SettingsPatch): Promise<Settings> {
  return invoke("update_settings", { patch });
}

export function beginShortcutCapture(): Promise<void> {
  return invoke("begin_shortcut_capture");
}

export function endShortcutCapture(): Promise<void> {
  return invoke("end_shortcut_capture");
}

export interface UpdateInfo {
  currentVersion: string;
  latestVersion: string;
  hasUpdate: boolean;
  releaseUrl: string;
  downloadUrl: string | null;
  notes: string;
}

export function checkUpdate(): Promise<UpdateInfo> {
  return invoke("check_update");
}

export function openReleaseUrl(url: string): Promise<void> {
  return invoke("open_release_url", { url });
}
