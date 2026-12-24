import { For, Show, createMemo } from "solid-js";
import { Database, HardDrive } from "lucide-solid";
import { fmtBytes, fmtDate } from "../api";
import type { BucketInfo, BucketSummary, ViewMode } from "../types";

interface BucketGridProps {
  buckets: BucketInfo[];
  summaries: Record<string, BucketSummary>;
  view: ViewMode;
  onOpenBucket: (bucket: string) => void;
}

export function BucketGrid(props: BucketGridProps) {
  const isList = () => props.view === "list";

  const stats = createMemo(() => {
    let loaded = 0;
    let totalBytes = 0;
    let totalObjects = 0;
    let anyTruncated = false;

    for (const b of props.buckets) {
      const s = props.summaries[b.name];
      if (s) {
        loaded += 1;
        totalBytes += s.total_bytes;
        totalObjects += s.object_count;
        if (s.truncated) anyTruncated = true;
      }
    }

    return {
      loaded,
      total: props.buckets.length,
      totalBytes,
      totalObjects,
      anyTruncated,
    };
  });

  const bucketSub = (b: BucketInfo) => {
    const s = props.summaries[b.name];
    if (!s) return fmtDate(b.creation_date) || "Bucket";
    const plus = s.truncated ? "+" : "";
    const countLabel = s.object_count === 1 ? "file" : "files";
    return `${fmtBytes(s.total_bytes)}${plus} · ${s.object_count.toLocaleString()}${plus} ${countLabel}`;
  };

  return (
    <Show
      when={props.buckets.length > 0}
      fallback={<div class="empty">No buckets found.</div>}
    >
      <div class="bucket-summary-bar">
        <div class="bucket-summary-title">
          <HardDrive class="btn-icon" />
          <span>Storage Summary</span>
        </div>
        <div class="bucket-summary-stats">
          <div class="bucket-summary-stat">
            <span class="bucket-summary-label">Buckets</span>
            <span class="bucket-summary-val">{stats().total}</span>
          </div>
          <div class="bucket-summary-stat">
            <span class="bucket-summary-label">Objects</span>
            <span class="bucket-summary-val">
              {stats().loaded > 0
                ? `${stats().totalObjects.toLocaleString()}${stats().anyTruncated ? "+" : ""}`
                : "—"}
            </span>
          </div>
          <div class="bucket-summary-stat">
            <span class="bucket-summary-label">Used</span>
            <span class="bucket-summary-val">
              {stats().loaded > 0
                ? `${fmtBytes(stats().totalBytes)}${stats().anyTruncated ? "+" : ""}`
                : "—"}
            </span>
          </div>
          <Show when={stats().loaded < stats().total}>
            <span class="bucket-summary-loading">
              Scanning {stats().loaded}/{stats().total}…
            </span>
          </Show>
        </div>
      </div>

      <div
        class={
          isList()
            ? "list"
            : props.view === "compact"
              ? "grid compact"
              : "grid"
        }
      >
        <For each={props.buckets}>
          {(b) => (
            <Show
              when={isList()}
              fallback={
                <div class="card" onClick={() => props.onOpenBucket(b.name)}>
                  <div class="thumb-wrap">
                    <div class="icon-badge">
                      <Database class="svg-icon svg-bucket" />
                    </div>
                  </div>
                  <div class="card-meta">
                    <div class="card-name">{b.name}</div>
                    <div class="card-sub">{bucketSub(b)}</div>
                  </div>
                </div>
              }
            >
              <div class="list-row" onClick={() => props.onOpenBucket(b.name)}>
                <div class="list-thumb">
                  <Database class="svg-icon svg-bucket" />
                </div>
                <div class="list-main">
                  <div class="list-name">{b.name}</div>
                  <div class="list-sub">{bucketSub(b)}</div>
                </div>
              </div>
            </Show>
          )}
        </For>
      </div>
    </Show>
  );
}
