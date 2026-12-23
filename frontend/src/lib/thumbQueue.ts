const MAX_CONCURRENT = 4;
const RETRY_DELAYS = [800, 2000, 4000];

let generation = 0;
let active = 0;
let queue: HTMLImageElement[] = [];
let observer: IntersectionObserver | null = null;

function pump(gen: number): void {
  if (gen !== generation) return;
  while (active < MAX_CONCURRENT && queue.length > 0) {
    const img = queue.shift()!;
    if (!img.isConnected || img.dataset.thumbLoaded === "1") continue;
    startLoad(img, gen);
  }
}

function startLoad(img: HTMLImageElement, gen: number): void {
  const url = img.dataset.thumbSrc;
  if (!url) return;
  active += 1;
  const attempt = Number(img.dataset.thumbAttempt || "0");

  const finish = () => {
    if (gen !== generation) return;
    active = Math.max(0, active - 1);
    pump(gen);
  };

  img.onload = () => {
    img.dataset.thumbLoaded = "1";
    img.dataset.thumbState = "loaded";
    img.parentElement?.classList.remove("is-loading");
    finish();
  };

  img.onerror = () => {
    if (gen !== generation) return;
    active = Math.max(0, active - 1);
    if (attempt < RETRY_DELAYS.length) {
      const delay = RETRY_DELAYS[attempt];
      img.dataset.thumbAttempt = String(attempt + 1);
      img.removeAttribute("src");
      setTimeout(() => {
        if (gen !== generation || !img.isConnected) return;
        queue.push(img);
        pump(gen);
      }, delay);
    } else {
      img.dataset.thumbState = "error";
      const wrap = img.parentElement;
      if (wrap) {
        wrap.classList.remove("is-loading");
        wrap.innerHTML = `<div class="${wrap.classList.contains("list-thumb") ? "list-fallback" : "icon-badge"}"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" class="svg-icon svg-image"><rect x="3" y="3" width="18" height="18" rx="2.5"/><circle cx="8.5" cy="8.5" r="1.5"/><polyline points="21 15 16 10 5 21"/></svg></div>`;
      }
    }
    pump(gen);
  };

  img.src = url;
}

function enqueue(img: HTMLImageElement, gen: number): void {
  if (gen !== generation || img.dataset.thumbQueued === "1") return;
  img.dataset.thumbQueued = "1";
  queue.push(img);
  pump(gen);
}

export function resetThumbQueue(): void {
  generation += 1;
  active = 0;
  queue = [];
  if (observer) {
    observer.disconnect();
    observer = null;
  }
}

export function observeThumbnails(container: HTMLElement): void {
  resetThumbQueue();
  const gen = generation;
  const imgs = Array.from(container.querySelectorAll<HTMLImageElement>("img[data-thumb-src]"));
  if (!imgs.length) return;

  if (!("IntersectionObserver" in window)) {
    imgs.forEach((img) => enqueue(img, gen));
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
  imgs.forEach((img) => observer!.observe(img));
}
