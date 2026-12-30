import { For, Show, createEffect, onCleanup } from "solid-js";
import { DropdownMenu } from "@kobalte/core/dropdown-menu";
import {
  Download,
  File,
  FileText,
  Film,
  Folder,
  Info,
  MoreHorizontal,
  Music,
  Trash2,
} from "lucide-solid";
import {
  AUDIO_EXT,
  IMAGE_EXT,
  PDF_EXT,
  TEXT_EXT,
  VIDEO_EXT,
  fmtBytes,
  fmtDate,
  objectUrl,
  thumbUrl,
} from "../api";
import { observeThumbnails, resetThumbQueue } from "../lib/thumbQueue";
import type { ObjectItem, ViewMode } from "../types";

interface ObjectBrowserProps {
  bucket: string;
  prefix: string;
  folders: string[];
  files: ObjectItem[];
  images: ObjectItem[];
  filter: string;
  view: ViewMode;
  readOnly: boolean;
  nextToken: string | null;
  loadingMore: boolean;
  onOpenFolder: (prefix: string) => void;
  onOpenLightbox: (imageIndex: number) => void;
  onOpenMedia: (item: ObjectItem, kind: "video" | "audio") => void;
  onOpenDoc: (item: ObjectItem, kind: "pdf" | "text") => void;
  onOpenMeta: (item: ObjectItem) => void;
  onDelete: (item: ObjectItem) => void;
  onDeleteFolder: (folderPrefix: string) => void;
  onLoadMore: () => void;
}

export function ObjectBrowser(props: ObjectBrowserProps) {
  let containerRef: HTMLDivElement | undefined;

  onCleanup(() => {
    resetThumbQueue();
  });

  const isList = () => props.view === "list";

  const thumbWidth = () =>
    isList() ? 128 : props.view === "compact" ? 256 : 400;

  createEffect(() => {
    void props.bucket;
    void props.prefix;
    void props.view;
    void props.files;
    void props.folders;
    queueMicrotask(() => {
      if (containerRef) observeThumbnails(containerRef);
    });
  });

  const renderFileIcon = (name: string) => {
    if (VIDEO_EXT.test(name)) return <Film class="svg-icon svg-video" />;
    if (AUDIO_EXT.test(name)) return <Music class="svg-icon svg-audio" />;
    if (PDF_EXT.test(name)) return <FileText class="svg-icon svg-pdf" />;
    if (TEXT_EXT.test(name)) return <FileText class="svg-icon svg-doc" />;
    return <File class="svg-icon svg-doc" />;
  };

  const handleFileClick = (f: ObjectItem) => {
    if (IMAGE_EXT.test(f.name)) {
      const idx = props.images.findIndex((img) => img.key === f.key);
      props.onOpenLightbox(idx);
    } else if (VIDEO_EXT.test(f.name)) {
      props.onOpenMedia(f, "video");
    } else if (AUDIO_EXT.test(f.name)) {
      props.onOpenMedia(f, "audio");
    } else if (PDF_EXT.test(f.name)) {
      props.onOpenDoc(f, "pdf");
    } else if (TEXT_EXT.test(f.name)) {
      props.onOpenDoc(f, "text");
    } else {
      window.location.href = objectUrl(props.bucket, f.key, true);
    }
  };

  const renderFileMenu = (f: ObjectItem, triggerClass: string) => (
    <DropdownMenu gutter={6} placement="bottom-end">
      <DropdownMenu.Trigger
        class={triggerClass}
        title="More actions"
        aria-label={`Actions for ${f.name}`}
        onClick={(e: MouseEvent) => e.stopPropagation()}
      >
        <MoreHorizontal class="btn-icon" />
      </DropdownMenu.Trigger>
      <DropdownMenu.Portal>
        <DropdownMenu.Content
          class="file-menu"
          onClick={(e: MouseEvent) => e.stopPropagation()}
        >
          <DropdownMenu.Item
            class="file-menu-item"
            onSelect={() => {
              window.location.href = objectUrl(props.bucket, f.key, true);
            }}
          >
            <Download class="btn-icon" />
            Download
          </DropdownMenu.Item>
          <DropdownMenu.Item
            class="file-menu-item"
            onSelect={() => props.onOpenMeta(f)}
          >
            <Info class="btn-icon" />
            Metadata
          </DropdownMenu.Item>
          <Show when={!props.readOnly}>
            <DropdownMenu.Separator class="file-menu-sep" />
            <DropdownMenu.Item
              class="file-menu-item danger"
              onSelect={() => props.onDelete(f)}
            >
              <Trash2 class="btn-icon" />
              Delete
            </DropdownMenu.Item>
          </Show>
        </DropdownMenu.Content>
      </DropdownMenu.Portal>
    </DropdownMenu>
  );

  const renderFolderMenu = (
    folderPrefix: string,
    label: string,
    triggerClass: string
  ) => (
    <Show when={!props.readOnly}>
      <DropdownMenu gutter={6} placement="bottom-end">
        <DropdownMenu.Trigger
          class={triggerClass}
          title="More actions"
          aria-label={`Actions for folder ${label}`}
          onClick={(e: MouseEvent) => e.stopPropagation()}
        >
          <MoreHorizontal class="btn-icon" />
        </DropdownMenu.Trigger>
        <DropdownMenu.Portal>
          <DropdownMenu.Content
            class="file-menu"
            onClick={(e: MouseEvent) => e.stopPropagation()}
          >
            <DropdownMenu.Item
              class="file-menu-item danger"
              onSelect={() => props.onDeleteFolder(folderPrefix)}
            >
              <Trash2 class="btn-icon" />
              Delete folder
            </DropdownMenu.Item>
          </DropdownMenu.Content>
        </DropdownMenu.Portal>
      </DropdownMenu>
    </Show>
  );

  return (
    <Show
      when={props.folders.length > 0 || props.files.length > 0}
      fallback={
        <div class="empty">
          {props.filter.trim() ? "No matching items." : "This folder is empty."}
        </div>
      }
    >
      <div
        ref={containerRef}
        class={
          isList()
            ? "list"
            : props.view === "compact"
              ? "grid compact"
              : "grid"
        }
      >
        <For each={props.folders}>
          {(folderPrefix) => {
            const label = () =>
              folderPrefix.slice(props.prefix.length).replace(/\/$/, "");
            return (
              <Show
                when={isList()}
                fallback={
                  <div
                    class="card"
                    onClick={() => props.onOpenFolder(folderPrefix)}
                  >
                    {renderFolderMenu(folderPrefix, label(), "card-menu-btn")}
                    <div class="thumb-wrap">
                      <div class="icon-badge">
                        <Folder class="svg-icon svg-folder" fill="currentColor" />
                      </div>
                    </div>
                    <div class="card-meta">
                      <div class="card-name">{label()}</div>
                      <div class="card-sub">Folder</div>
                    </div>
                  </div>
                }
              >
                <div
                  class="list-row"
                  onClick={() => props.onOpenFolder(folderPrefix)}
                >
                  <div class="list-thumb">
                    <Folder class="svg-icon svg-folder" fill="currentColor" />
                  </div>
                  <div class="list-main">
                    <div class="list-name">{label()}</div>
                    <div class="list-sub">Folder</div>
                  </div>
                  {renderFolderMenu(
                    folderPrefix,
                    label(),
                    "card-menu-btn list-menu-btn"
                  )}
                </div>
              </Show>
            );
          }}
        </For>

        <For each={props.files}>
          {(f) => {
            const isImg = () => IMAGE_EXT.test(f.name);
            const metaText = () =>
              `${fmtBytes(f.size)} · ${fmtDate(f.last_modified)}`;
            const version = () =>
              f.etag || `${f.last_modified || ""}:${f.size}`;
            const src = () =>
              /\.svg$/i.test(f.name)
                ? objectUrl(props.bucket, f.key)
                : thumbUrl(props.bucket, f.key, thumbWidth(), version());
            const cacheKey = () =>
              /\.svg$/i.test(f.name)
                ? ""
                : `${props.bucket}\0${f.key}\0${thumbWidth()}\0${version()}`;

            return (
              <Show
                when={isList()}
                fallback={
                  <div class="card" onClick={() => handleFileClick(f)}>
                    {renderFileMenu(f, "card-menu-btn")}
                    <div class={`thumb-wrap${isImg() ? " is-loading" : ""}`}>
                      <Show
                        when={isImg()}
                        fallback={
                          <div class="icon-badge">
                            {renderFileIcon(f.name)}
                          </div>
                        }
                      >
                        <img
                          data-thumb-src={src()}
                          data-thumb-cache-key={cacheKey()}
                          data-thumb-state="loading"
                          alt=""
                        />
                      </Show>
                    </div>
                    <div class="card-meta">
                      <div class="card-name">{f.name}</div>
                      <div class="card-sub">{metaText()}</div>
                    </div>
                  </div>
                }
              >
                <div class="list-row" onClick={() => handleFileClick(f)}>
                  <div class={`list-thumb${isImg() ? " is-loading" : ""}`}>
                    <Show when={isImg()} fallback={renderFileIcon(f.name)}>
                      <img
                        data-thumb-src={src()}
                        data-thumb-cache-key={cacheKey()}
                        data-thumb-state="loading"
                        alt=""
                      />
                    </Show>
                  </div>
                  <div class="list-main">
                    <div class="list-name">{f.name}</div>
                    <div class="list-sub">{metaText()}</div>
                  </div>
                  <button
                    class="list-dl"
                    type="button"
                    onClick={(e) => {
                      e.stopPropagation();
                      window.location.href = objectUrl(props.bucket, f.key, true);
                    }}
                  >
                    <Download class="btn-icon" />
                    Download
                  </button>
                  {renderFileMenu(f, "card-menu-btn list-menu-btn")}
                </div>
              </Show>
            );
          }}
        </For>
      </div>

      <Show when={props.nextToken}>
        <div class="load-more-wrap">
          <button
            type="button"
            disabled={props.loadingMore}
            onClick={() => props.onLoadMore()}
          >
            {props.loadingMore ? "Loading..." : "Load more"}
          </button>
        </div>
      </Show>
    </Show>
  );
}
