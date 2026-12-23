import { For, Show } from "solid-js";
import { Database } from "lucide-solid";
import { fmtDate } from "../api";
import type { BucketInfo, ViewMode } from "../types";

interface BucketGridProps {
  buckets: BucketInfo[];
  view: ViewMode;
  onOpenBucket: (bucket: string) => void;
}

export function BucketGrid(props: BucketGridProps) {
  const isList = () => props.view === "list";

  return (
    <Show
      when={props.buckets.length > 0}
      fallback={<div class="empty">No buckets found.</div>}
    >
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
                    <div class="card-sub">
                      {fmtDate(b.creation_date) || "Bucket"}
                    </div>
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
                  <div class="list-sub">
                    {fmtDate(b.creation_date) || "Bucket"}
                  </div>
                </div>
              </div>
            </Show>
          )}
        </For>
      </div>
    </Show>
  );
}
