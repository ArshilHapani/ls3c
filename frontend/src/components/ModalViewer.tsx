import { Show, createEffect, createSignal, onCleanup } from "solid-js";
import { fmtBytes, getObjectMeta, objectUrl, thumbUrl } from "../api";
import { shareOrDownload } from "../lib/share";
import type { ModalState, ObjectItem, ObjectMetadata } from "../types";

interface ModalViewerProps {
  bucket: string;
  modal: ModalState;
  images: ObjectItem[];
  readOnly: boolean;
  onClose: () => void;
  onStepLightbox: (delta: number) => void;
  onDelete: (item: ObjectItem) => void;
  onUnauthorized: () => void;
}

const MIN_SCALE = 1;
const MAX_SCALE = 8;

export function ModalViewer(props: ModalViewerProps) {
  let modalRef: HTMLDivElement | undefined;
  let stageRef: HTMLDivElement | undefined;
  let imgRef: HTMLImageElement | undefined;

  const [scale, setScale] = createSignal(1);
  const [panX, setPanX] = createSignal(0);
  const [panY, setPanY] = createSignal(0);
  const [dragging, setDragging] = createSignal(false);
  const [isFullscreen, setIsFullscreen] = createSignal(false);
  const [origState, setOrigState] = createSignal<"idle" | "loading" | "loaded">("idle");
  const [imgSrc, setImgSrc] = createSignal("");
  const [previewError, setPreviewError] = createSignal(false);
  const [previewAttempt, setPreviewAttempt] = createSignal(0);

  const [docText, setDocText] = createSignal("");
  const [docLoading, setDocLoading] = createSignal(false);
  const [metaData, setMetaData] = createSignal<ObjectMetadata | null>(null);
  const [metaError, setMetaError] = createSignal<string | null>(null);

  const pointers = new Map<number, { x: number; y: number }>();
  let pinchDist = 0;
  let swipeX: number | null = null;
  let lastTap = 0;
  let moved = false;

  const currentItem = (): ObjectItem | null => {
    const m = props.modal;
    if (m.kind === "lightbox") return props.images[m.index] ?? null;
    if (m.kind === "media" || m.kind === "doc" || m.kind === "meta") return m.item;
    return null;
  };

  const clampPan = (nextScale: number, x: number, y: number) => {
    if (!imgRef || !stageRef || nextScale <= 1) return { x: 0, y: 0 };
    const sr = stageRef.getBoundingClientRect();
    const w = imgRef.offsetWidth * nextScale;
    const h = imgRef.offsetHeight * nextScale;
    const maxX = Math.max(0, (w - sr.width) / 2);
    const maxY = Math.max(0, (h - sr.height) / 2);
    return {
      x: Math.max(-maxX, Math.min(maxX, x)),
      y: Math.max(-maxY, Math.min(maxY, y)),
    };
  };

  const resetZoom = () => {
    setScale(1);
    setPanX(0);
    setPanY(0);
    pointers.clear();
    pinchDist = 0;
    swipeX = null;
    setDragging(false);
  };

  const zoomTo = (nextScaleRaw: number, clientX?: number, clientY?: number) => {
    const rect = stageRef?.getBoundingClientRect();
    const px = rect ? (clientX ?? rect.left + rect.width / 2) - (rect.left + rect.width / 2) : 0;
    const py = rect ? (clientY ?? rect.top + rect.height / 2) - (rect.top + rect.height / 2) : 0;
    const nextScale = Math.min(MAX_SCALE, Math.max(MIN_SCALE, nextScaleRaw));
    const ratio = nextScale / scale();
    const nextX = nextScale === 1 ? 0 : px - (px - panX()) * ratio;
    const nextY = nextScale === 1 ? 0 : py - (py - panY()) * ratio;
    const clamped = clampPan(nextScale, nextX, nextY);
    setScale(nextScale);
    setPanX(clamped.x);
    setPanY(clamped.y);
  };

  // Sync modal state changes (lightbox image, doc text, metadata)
  createEffect(() => {
    const m = props.modal;
    resetZoom();

    if (m.kind === "lightbox") {
      const item = props.images[m.index];
      if (!item) return;
      const keepRaw = /\.(gif|svg)$/i.test(item.name);
      setPreviewError(false);
      setPreviewAttempt(0);
      setOrigState(keepRaw ? "loaded" : "idle");
      const version = item.etag || `${item.last_modified || ""}:${item.size}`;
      setImgSrc(
        keepRaw
          ? objectUrl(props.bucket, item.key)
          : thumbUrl(props.bucket, item.key, 1200, version)
      );
      // Preload neighbours
      [-1, 1].forEach((d) => {
        if (props.images.length <= 1) return;
        const n = props.images[(m.index + d + props.images.length) % props.images.length];
        if (!n || n.key === item.key) return;
        const nVer = n.etag || `${n.last_modified || ""}:${n.size}`;
        const img = new Image();
        img.src = /\.(gif|svg)$/i.test(n.name)
          ? objectUrl(props.bucket, n.key)
          : thumbUrl(props.bucket, n.key, 1200, nVer);
      });
    } else if (m.kind === "doc" && m.docKind === "text") {
      setDocLoading(true);
      setDocText("Loading...");
      fetch(objectUrl(props.bucket, m.item.key), { credentials: "same-origin" })
        .then((res) => res.text())
        .then((txt) => setDocText(txt))
        .catch(() => setDocText("Failed to load file."))
        .finally(() => setDocLoading(false));
    } else if (m.kind === "meta") {
      setMetaData(null);
      setMetaError(null);
      getObjectMeta(props.bucket, m.item.key, props.onUnauthorized)
        .then((d) => setMetaData(d))
        .catch((err) =>
          setMetaError(err instanceof Error ? err.message : "Failed to load metadata")
        );
    }
  });

  const onFullscreenChange = () => {
    setIsFullscreen(Boolean(document.fullscreenElement));
    const clamped = clampPan(scale(), panX(), panY());
    setPanX(clamped.x);
    setPanY(clamped.y);
  };

  const onKeyDown = (e: KeyboardEvent) => {
    if (props.modal.kind === "none") return;
    if (e.key === "Escape" && !document.fullscreenElement) props.onClose();
    if (props.modal.kind === "lightbox") {
      if (e.key === "ArrowLeft") props.onStepLightbox(-1);
      if (e.key === "ArrowRight") props.onStepLightbox(1);
      if (e.key === "+" || e.key === "=") zoomTo(scale() * 1.25);
      if (e.key === "-" || e.key === "_") zoomTo(scale() / 1.25);
      if (e.key === "0") resetZoom();
      if (e.key === "f" || e.key === "F") toggleFullscreen();
    }
  };

  document.addEventListener("fullscreenchange", onFullscreenChange);
  document.addEventListener("keydown", onKeyDown);
  onCleanup(() => {
    document.removeEventListener("fullscreenchange", onFullscreenChange);
    document.removeEventListener("keydown", onKeyDown);
  });

  const toggleFullscreen = () => {
    if (document.fullscreenElement) {
      document.exitFullscreen().catch(() => {});
    } else {
      modalRef?.requestFullscreen?.().catch(() => {});
    }
  };

  const handleClose = () => {
    if (document.fullscreenElement) {
      document.exitFullscreen().catch(() => {});
    }
    props.onClose();
  };

  const endPointer = (e: PointerEvent) => {
    if (!pointers.has(e.pointerId)) return;
    pointers.delete(e.pointerId);
    setDragging(false);
    if (pointers.size > 0) return;
    pinchDist = 0;
    if (props.modal.kind !== "lightbox") return;
    if (e.pointerType === "touch" && !moved) {
      const now = Date.now();
      if (now - lastTap < 300) {
        zoomTo(scale() > 1 ? 1 : 2.5, e.clientX, e.clientY);
        lastTap = 0;
        swipeX = null;
        return;
      }
      lastTap = now;
    }
    if (scale() === 1 && swipeX !== null && e.pointerType !== "mouse") {
      const dx = e.clientX - swipeX;
      if (Math.abs(dx) > 50) props.onStepLightbox(dx < 0 ? 1 : -1);
    }
    swipeX = null;
  };

  const isLightbox = () => props.modal.kind === "lightbox";
  const showShare = () => props.modal.kind !== "meta";
  const showDelete = () =>
    !props.readOnly && props.modal.kind !== "none" && props.modal.kind !== "meta";

  return (
    <div ref={modalRef} class={`modal${props.modal.kind !== "none" ? " open" : ""}`}>
      <div class="modal-bar">
        <div class="modal-title">
          {props.modal.kind === "meta"
            ? `Metadata · ${props.modal.item.name}`
            : currentItem()?.name ?? ""}
        </div>

        <Show when={isLightbox() && props.modal.kind === "lightbox"}>
          <span class="viewer-counter" aria-live="polite">
            {props.modal.kind === "lightbox"
              ? `${props.modal.index + 1} / ${props.images.length}`
              : ""}
          </span>
        </Show>

        <div class={`viewer-controls${isLightbox() ? " open" : ""}`} role="group" aria-label="Image viewer controls">
          <button type="button" aria-label="Zoom out" title="Zoom out (-)" onClick={() => zoomTo(scale() / 1.25)}>
            −
          </button>
          <button
            type="button"
            class="zoom-reset-btn"
            aria-label="Reset zoom"
            title="Reset zoom (0)"
            onClick={resetZoom}
          >
            {Math.round(scale() * 100)}%
          </button>
          <button type="button" aria-label="Zoom in" title="Zoom in (+)" onClick={() => zoomTo(scale() * 1.25)}>
            +
          </button>
          <Show when={document.fullscreenEnabled}>
            <button
              type="button"
              aria-label="Toggle fullscreen"
              title="Toggle fullscreen (F)"
              onClick={toggleFullscreen}
            >
              {isFullscreen() ? "⛶ Exit" : "⛶"}
            </button>
          </Show>
        </div>

        <Show when={isLightbox() && origState() !== "loaded"}>
          <button
            type="button"
            disabled={origState() === "loading"}
            onClick={() => {
              const item = currentItem();
              if (!item) return;
              setOrigState("loading");
              setImgSrc(objectUrl(props.bucket, item.key));
            }}
          >
            {origState() === "loading" ? "Loading..." : "Original"}
          </button>
        </Show>

        <Show when={showDelete()}>
          <button
            type="button"
            class="danger"
            onClick={() => {
              const item = currentItem();
              if (item) props.onDelete(item);
            }}
          >
            Delete
          </button>
        </Show>

        <Show when={showShare()}>
          <button
            type="button"
            onClick={() => {
              const item = currentItem();
              if (item) shareOrDownload(props.bucket, item);
            }}
          >
            Share / Download
          </button>
        </Show>

        <button type="button" onClick={handleClose}>
          Close
        </button>
      </div>

      <div
        ref={stageRef}
        class={`modal-stage${isLightbox() ? " viewer-active" : ""}`}
        onWheel={(e) => {
          if (!isLightbox()) return;
          e.preventDefault();
          zoomTo(scale() * Math.exp(-e.deltaY * 0.0015), e.clientX, e.clientY);
        }}
        onDblClick={(e) => {
          if (!isLightbox() || (e.target as HTMLElement).closest(".nav-btn")) return;
          zoomTo(scale() > 1 ? 1 : 2.5, e.clientX, e.clientY);
        }}
        onPointerDown={(e) => {
          if (!isLightbox() || (e.target as HTMLElement).closest(".nav-btn")) return;
          stageRef?.setPointerCapture(e.pointerId);
          pointers.set(e.pointerId, { x: e.clientX, y: e.clientY });
          moved = false;
          if (pointers.size === 1) swipeX = e.clientX;
          if (pointers.size === 2) {
            const [a, b] = [...pointers.values()];
            pinchDist = Math.hypot(a.x - b.x, a.y - b.y);
            swipeX = null;
          }
          setDragging(true);
        }}
        onPointerMove={(e) => {
          if (!pointers.has(e.pointerId)) return;
          const prev = pointers.get(e.pointerId)!;
          pointers.set(e.pointerId, { x: e.clientX, y: e.clientY });
          if (pointers.size === 2) {
            const [a, b] = [...pointers.values()];
            const dist = Math.hypot(a.x - b.x, a.y - b.y);
            if (pinchDist > 0) {
              zoomTo(scale() * (dist / pinchDist), (a.x + b.x) / 2, (a.y + b.y) / 2);
            }
            pinchDist = dist;
            moved = true;
          } else if (scale() > 1) {
            const clamped = clampPan(
              scale(),
              panX() + (e.clientX - prev.x),
              panY() + (e.clientY - prev.y)
            );
            if (Math.abs(e.clientX - prev.x) + Math.abs(e.clientY - prev.y) > 2) moved = true;
            setPanX(clamped.x);
            setPanY(clamped.y);
          }
        }}
        onPointerUp={endPointer}
        onPointerCancel={endPointer}
        onDragStart={(e) => e.preventDefault()}
      >
        <Show when={props.modal.kind === "lightbox"}>
          <button
            class="nav-btn prev"
            type="button"
            aria-label="Previous image"
            onClick={(e) => {
              e.stopPropagation();
              props.onStepLightbox(-1);
            }}
          >
            ‹
          </button>
          <img
            ref={imgRef}
            src={imgSrc()}
            alt={currentItem()?.name ?? ""}
            draggable={false}
            class={scale() > 1 ? (dragging() ? "zoomed dragging" : "zoomed") : ""}
            style={{
              display: previewError() ? "none" : "block",
              transform: `translate3d(${panX()}px, ${panY()}px, 0) scale(${scale()})`,
              transition: dragging() || scale() === 1 ? "none" : "transform 0.08s ease-out",
            }}
            onLoad={() => {
              setPreviewError(false);
              if (origState() === "loading") {
                setOrigState("loaded");
                const clamped = clampPan(scale(), panX(), panY());
                setPanX(clamped.x);
                setPanY(clamped.y);
              }
            }}
            onError={() => {
              const item = currentItem();
              if (!item) return;
              const attempt = previewAttempt();
              if (attempt === 0) {
                setPreviewAttempt(1);
                setTimeout(() => {
                  if (currentItem()?.key === item.key) {
                    setImgSrc(thumbUrl(props.bucket, item.key, 1200));
                  }
                }, 800);
              } else if (attempt === 1 && origState() !== "loaded") {
                setPreviewAttempt(2);
                setImgSrc(thumbUrl(props.bucket, item.key, 400));
              } else {
                setPreviewError(true);
              }
            }}
          />
          <Show when={previewError()}>
            <div class="center-box" style={{ margin: "auto", "text-align": "center" }}>
              <p class="error-msg" style={{ margin: "0 0 14px" }}>
                Failed to load image preview.
              </p>
              <div style={{ display: "flex", gap: "8px", "justify-content": "center" }}>
                <button
                  type="button"
                  onClick={() => {
                    const item = currentItem();
                    if (!item) return;
                    setPreviewError(false);
                    setPreviewAttempt(0);
                    setImgSrc(thumbUrl(props.bucket, item.key, 1200));
                  }}
                >
                  Retry
                </button>
                <button
                  type="button"
                  class="primary"
                  onClick={() => {
                    const item = currentItem();
                    if (!item) return;
                    setPreviewError(false);
                    setOrigState("loading");
                    setImgSrc(objectUrl(props.bucket, item.key));
                  }}
                >
                  Open original
                </button>
              </div>
            </div>
          </Show>
          <button
            class="nav-btn next"
            type="button"
            aria-label="Next image"
            onClick={(e) => {
              e.stopPropagation();
              props.onStepLightbox(1);
            }}
          >
            ›
          </button>
        </Show>

        <Show when={props.modal.kind === "media" && props.modal}>
          {(m) =>
            m().kind === "media" && m().mediaKind === "video" ? (
              <video controls autoplay playsinline src={objectUrl(props.bucket, m().item.key)} />
            ) : (
              m().kind === "media" && (
                <audio controls autoplay src={objectUrl(props.bucket, m().item.key)} />
              )
            )
          }
        </Show>

        <Show when={props.modal.kind === "doc" && props.modal}>
          {(m) =>
            m().kind === "doc" && m().docKind === "pdf" ? (
              <iframe src={objectUrl(props.bucket, m().item.key)} />
            ) : (
              <pre>{docLoading() ? "Loading..." : docText()}</pre>
            )
          }
        </Show>

        <Show when={props.modal.kind === "meta"}>
          <pre>
            {metaError()
              ? `Failed to load metadata: ${metaError()}`
              : metaData()
                ? [
                    `Bucket:        ${metaData()!.bucket}`,
                    `Key:           ${metaData()!.key}`,
                    `Content-Type:  ${metaData()!.content_type || "-"}`,
                    `Size:          ${metaData()!.content_length != null ? `${fmtBytes(metaData()!.content_length)} (${metaData()!.content_length} B)` : "-"}`,
                    `Last Modified: ${metaData()!.last_modified || "-"}`,
                    `ETag:          ${metaData()!.etag || "-"}`,
                    `Storage Class: ${metaData()!.storage_class || "-"}`,
                    ...(Object.keys(metaData()!.metadata || {}).length
                      ? [
                          "",
                          "User Metadata:",
                          ...Object.entries(metaData()!.metadata).map(
                            ([k, v]) => `  ${k}: ${v}`
                          ),
                        ]
                      : []),
                  ].join("\n")
                : "Loading..."}
          </pre>
        </Show>
      </div>
    </div>
  );
}
