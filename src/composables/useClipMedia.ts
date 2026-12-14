import { computed, onScopeDispose, ref, type ComputedRef } from "vue";
import { clipImage, clipThumb, type Clip } from "../api";
import { errorMessage } from "../utils/runtime";

/** 图片以 data URL 取回，按条目做有界 LRU 缓存，避免持续浏览大图时内存无限增长。 */
const THUMB_CACHE_LIMIT = 150;
const FULL_IMAGE_CACHE_LIMIT = 12;
const THUMB_MAX_CONCURRENCY = 4;

function touchOrder(order: number[], id: number) {
  const index = order.indexOf(id);
  if (index >= 0) order.splice(index, 1);
  order.push(id);
}

function removeFromOrder(order: number[], id: number) {
  const index = order.indexOf(id);
  if (index >= 0) order.splice(index, 1);
}

export function useClipMedia(
  clipMap: ComputedRef<Map<number, Clip>>,
  current: ComputedRef<Clip | null>,
  onError: (message: string) => void,
) {
  const thumbs = ref<Record<number, string>>({});
  const fullImages = ref<Record<number, string>>({});
  const thumbOrder: number[] = [];
  const fullImageOrder: number[] = [];
  const thumbMiss = new Set<number>();
  const thumbPending = new Map<number, number>();
  const fullImagePending = new Set<number>();
  let thumbDesired = new Set<number>();
  let thumbQueue: number[] = [];
  let thumbActive = 0;
  let thumbTicket = 0;
  let disposed = false;

  onScopeDispose(() => {
    disposed = true;
  });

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
          if (!clipMap.value.has(id)) return;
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

  function loadVisibleThumbs(visibleImageIds: number[]) {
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
    for (const id of visibleImageIds) {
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
        onError(errorMessage(err));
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

  function clearFullImageCache() {
    if (fullImageOrder.length === 0) return;
    fullImages.value = {};
    fullImageOrder.length = 0;
  }

  function clearThumbMiss(id: number) {
    thumbMiss.delete(id);
  }

  function dropMediaCache(id: number) {
    thumbMiss.delete(id);
    thumbPending.delete(id);
    fullImagePending.delete(id);
    removeFromOrder(thumbOrder, id);
    removeFromOrder(fullImageOrder, id);
    delete thumbs.value[id];
    delete fullImages.value[id];
  }

  function pruneMediaCache(validIds: Set<number>) {
    for (const key of Object.keys(thumbs.value)) {
      const id = Number(key);
      if (!validIds.has(id)) dropMediaCache(id);
    }
    for (const key of Object.keys(fullImages.value)) {
      const id = Number(key);
      if (!validIds.has(id)) dropMediaCache(id);
    }
    for (const id of [...thumbMiss]) {
      if (!validIds.has(id)) thumbMiss.delete(id);
    }
  }

  return {
    thumbs,
    currentImage,
    loadVisibleThumbs,
    loadFullImage,
    clearFullImageCache,
    clearThumbMiss,
    dropMediaCache,
    pruneMediaCache,
  };
}
