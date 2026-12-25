import { getCachedThumb, putCachedThumb } from "./thumbCache";

const MAX_CONCURRENT = 4;
const RETRY_DELAYS = [800, 2000, 4000];

let generation = 0;
let active = 0;
let queue: HTMLImageElement[] = [];
let observer: IntersectionObserver | null = null;
const activeObjectUrls = new Set<string>();

function revokeActiveUrls(keep?: Set<string>): void {
  for (const url of activeObjectUrls) {
    if (keep?.has(url)) continue;
    URL.revokeObjectURL(url);
    activeObjectUrls.delete(url);
  }
}

function isLoadedForCurrentSrc(img: HTMLImageElement): boolean {
  return (
    img.dataset.thumbLoaded === "1" &&
    Boolean(img.dataset.thumbSrc) &&
    img.dataset.thumbLoadedSrc === img.dataset.thumbSrc
  );
}

function pump(gen: number): void {
  if (gen !== generation) return;
  while (active < MAX_CONCURRENT && queue.length > 0) {
    const img = queue.shift()!;
    if (!img.isConnected || isLoadedForCurrentSrc(img)) continue;
    void startLoad(img, gen);
  }
}

function applyFallbackIcon(img: HTMLImageElement): void {
  img.dataset.thumbState = "error";
  const wrap = img.parentElement;
  if (wrap) {
    wrap.classList.remove("is-loading");
    wrap.innerHTML = `<div class="${wrap.classList.contains("list-thumb") ? "list-fallback" : "icon-badge"}"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" class="svg-icon svg-image"><rect x="3" y="3" width="18" height="18" rx="2.5"/><circle cx="8.5" cy="8.5" r="1.5"/><polyline points="21 15 16 10 5 21"/></svg></div>`;
  }
}

async function startLoad(img: HTMLImageElement, gen: number): Promise<void> {
  const url = img.dataset.thumbSrc;
  const cacheKey = img.dataset.thumbCacheKey || "";
  if (!url) return;
  active += 1;

  const finish = () => {
    if (gen !== generation) return;
    active = Math.max(0, active - 1);
    pump(gen);
  };

  const assignBlob = (blob: Blob) => {
    if (gen !== generation || !img.isConnected) {
      finish();
      return;
    }
    const prevSrc = img.src;
    const objUrl = URL.createObjectURL(blob);
    activeObjectUrls.add(objUrl);
    img.onload = () => {
      if (prevSrc && activeObjectUrls.has(prevSrc) && prevSrc !== objUrl) {
        URL.revokeObjectURL(prevSrc);
        activeObjectUrls.delete(prevSrc);
      }
      img.dataset.thumbLoaded = "1";
      img.dataset.thumbLoadedSrc = url;
      img.dataset.thumbState = "loaded";
      img.parentElement?.classList.remove("is-loading");
      finish();
    };
    img.onerror = () => {
      URL.revokeObjectURL(objUrl);
      activeObjectUrls.delete(objUrl);
      applyFallbackIcon(img);
      finish();
    };
    img.src = objUrl;
  };

  try {
    // 1. Check client-side IndexedDB soft cache first (zero server traffic).
    if (cacheKey) {
      const cached = await getCachedThumb(cacheKey);
      if (gen !== generation || !img.isConnected) {
        finish();
        return;
      }
      if (cached) {
        assignBlob(cached);
        return;
      }
    }

    // 2. Fetch from server and store in IndexedDB on success.
    const res = await fetch(url, { credentials: "same-origin" });
    if (!res.ok) throw new Error(`HTTP ${res.status}`);
    const blob = await res.blob();
    if (gen !== generation || !img.isConnected) {
      finish();
      return;
    }
    if (cacheKey) {
      void putCachedThumb(cacheKey, blob);
    }
    assignBlob(blob);
  } catch {
    if (gen !== generation) return;
    active = Math.max(0, active - 1);
    const attempt = Number(img.dataset.thumbAttempt || "0");
    if (attempt < RETRY_DELAYS.length) {
      const delay = RETRY_DELAYS[attempt];
      img.dataset.thumbAttempt = String(attempt + 1);
      setTimeout(() => {
        if (gen !== generation || !img.isConnected) return;
        queue.push(img);
        pump(gen);
      }, delay);
    } else {
      applyFallbackIcon(img);
    }
    pump(gen);
  }
}

function enqueue(img: HTMLImageElement, gen: number): void {
  if (gen !== generation || img.dataset.thumbQueued === "1") return;
  img.dataset.thumbQueued = "1";
  queue.push(img);
  pump(gen);
}

function resetPendingQueue(): void {
  generation += 1;
  active = 0;
  queue = [];
  if (observer) {
    observer.disconnect();
    observer = null;
  }
}

export function resetThumbQueue(): void {
  resetPendingQueue();
  revokeActiveUrls();
}

export function observeThumbnails(container: HTMLElement): void {
  resetPendingQueue();
  const gen = generation;
  const imgs = Array.from(container.querySelectorAll<HTMLImageElement>("img[data-thumb-src]"));
  const keptUrls = new Set<string>();
  const toObserve: HTMLImageElement[] = [];

  for (const img of imgs) {
    if (isLoadedForCurrentSrc(img)) {
      if (img.src) keptUrls.add(img.src);
      continue;
    }
    delete img.dataset.thumbLoaded;
    delete img.dataset.thumbLoadedSrc;
    delete img.dataset.thumbQueued;
    delete img.dataset.thumbAttempt;
    img.dataset.thumbState = "loading";
    img.parentElement?.classList.add("is-loading");
    toObserve.push(img);
  }

  revokeActiveUrls(keptUrls);
  if (!toObserve.length) return;

  if (!("IntersectionObserver" in window)) {
    toObserve.forEach((img) => enqueue(img, gen));
    return;
  }

  observer = new IntersectionObserver(
    (entries) => {
      if (gen !== generation) return;
      entries.forEach((entry) => {
        if (!entry.isIntersecting) return;
        const img = entry.target as HTMLImageElement;
        observer?.unobserve(img);
        enqueue(img, gen);
      });
    },
    { rootMargin: "300px" }
  );
  toObserve.forEach((img) => observer!.observe(img));
}
