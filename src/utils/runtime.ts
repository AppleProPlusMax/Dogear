export function isTauri(): boolean {
  return "__TAURI_INTERNALS__" in window;
}

export function errorMessage(err: unknown): string {
  return err instanceof Error ? err.message : String(err);
}
