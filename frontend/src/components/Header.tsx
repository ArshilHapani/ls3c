import { For, Show, createSignal } from "solid-js";
import {
  ArrowUpDown,
  ChevronRight,
  FolderPlus,
  FolderUp,
  Grid3x3,
  LayoutGrid,
  List,
  LogOut,
  Menu,
  Search,
  Upload,
} from "lucide-solid";
import type { ViewMode } from "../types";
import type { UploadEntry } from "../lib/upload";

interface HeaderProps {
  appTitle: string;
  authenticated: boolean;
  authEnabled: boolean;
  readOnly: boolean;
  bucket: string | null;
  prefix: string;
  filter: string;
  view: ViewMode;
  newestFirst: boolean;
  uploadStatus: string | null;
  bucketCount: number;
  folderCount: number;
  fileCount: number;
  onBrandClick: () => void;
  onNavigateFolder: (bucket: string, prefix: string) => void;
  onFilterChange: (val: string) => void;
  onViewChange: (view: ViewMode) => void;
  onToggleSort: () => void;
  onUploadEntries: (entries: UploadEntry[]) => void;
  onNewFolder: () => void;
  onLogout: () => void;
}

export function Header(props: HeaderProps) {
  const [menuOpen, setMenuOpen] = createSignal(false);
  let uploadInputRef: HTMLInputElement | undefined;
  let uploadFolderInputRef: HTMLInputElement | undefined;

  const prefixParts = () => props.prefix.split("/").filter(Boolean);

  return (
    <header>
      <div class="header-row">
        <div class="brand" onClick={() => props.onBrandClick()}>
          <img src="/logo.png" alt="ls3c logo" />
          <span>{props.appTitle}</span>
        </div>

        <Show when={props.authenticated}>
          <button
            class="menu-toggle"
            type="button"
            aria-expanded={menuOpen()}
            onClick={(e) => {
              e.stopPropagation();
              setMenuOpen((v) => !v);
            }}
          >
            <Menu class="btn-icon" />
            Menu
          </button>
        </Show>

        <Show when={props.authenticated}>
          <div class={`header-actions${menuOpen() ? " open" : ""}`}>
            <Show when={props.bucket}>
              <div class="search-wrap">
                <Search class="btn-icon" />
                <input
                  class="search-input"
                  type="search"
                  placeholder="Filter..."
                  value={props.filter}
                  onInput={(e) => props.onFilterChange(e.currentTarget.value)}
                />
              </div>
            </Show>

            <Show when={props.bucket && !props.readOnly}>
              <input
                ref={uploadInputRef}
                type="file"
                multiple
                style={{ display: "none" }}
                onChange={(e) => {
                  const files = Array.from(e.currentTarget.files || []);
                  e.currentTarget.value = "";
                  props.onUploadEntries(files.map((file) => ({ file, relPath: file.name })));
                }}
              />
              <input
                ref={uploadFolderInputRef}
                type="file"
                multiple
                // @ts-expect-error webkitdirectory is non-standard
                webkitdirectory=""
                style={{ display: "none" }}
                onChange={(e) => {
                  const files = Array.from(e.currentTarget.files || []);
                  e.currentTarget.value = "";
                  props.onUploadEntries(
                    files.map((file) => ({
                      file,
                      relPath: file.webkitRelativePath || file.name,
                    }))
                  );
                }}
              />
              <button
                class="primary"
                type="button"
                disabled={props.uploadStatus !== null}
                onClick={() => uploadInputRef?.click()}
              >
                <Upload class="btn-icon" />
                {props.uploadStatus ?? "Upload"}
              </button>
              <button
                type="button"
                disabled={props.uploadStatus !== null}
                onClick={() => uploadFolderInputRef?.click()}
              >
                <FolderUp class="btn-icon" />
                Upload Folder
              </button>
              <button type="button" onClick={() => props.onNewFolder()}>
                <FolderPlus class="btn-icon" />
                New Folder
              </button>
            </Show>

            <div class="view-group" role="group" aria-label="View mode">
              <button
                type="button"
                class={props.view === "grid" ? "active" : ""}
                title="Grid view"
                onClick={() => props.onViewChange("grid")}
              >
                <LayoutGrid class="btn-icon" />
                Grid
              </button>
              <button
                type="button"
                class={props.view === "compact" ? "active" : ""}
                title="Compact view"
                onClick={() => props.onViewChange("compact")}
              >
                <Grid3x3 class="btn-icon" />
                Compact
              </button>
              <button
                type="button"
                class={props.view === "list" ? "active" : ""}
                title="List view"
                onClick={() => props.onViewChange("list")}
              >
                <List class="btn-icon" />
                List
              </button>
            </div>

            <button
              type="button"
              class={props.newestFirst ? "active" : ""}
              title="Toggle newest-first sort"
              onClick={() => props.onToggleSort()}
            >
              <ArrowUpDown class="btn-icon" />
              Newest first
            </button>

            <Show when={props.authEnabled}>
              <button type="button" onClick={() => props.onLogout()}>
                <LogOut class="btn-icon" />
                Logout
              </button>
            </Show>
          </div>
        </Show>
      </div>

      <Show when={props.authenticated}>
        <div class="breadcrumbs-row">
          <nav class="breadcrumbs">
            <span
              class={`crumb${!props.bucket ? " current" : ""}`}
              onClick={() => {
                if (props.bucket) props.onBrandClick();
              }}
            >
              Buckets
            </span>

            <Show when={props.bucket}>
              {(b) => (
                <>
                  <ChevronRight class="btn-icon crumb-sep" />
                  <span
                    class={`crumb${!props.prefix ? " current" : ""}`}
                    onClick={() => {
                      if (props.prefix) props.onNavigateFolder(b(), "");
                    }}
                  >
                    {b()}
                  </span>
                  <For each={prefixParts()}>
                    {(part, idx) => {
                      const target = () =>
                        `${prefixParts().slice(0, idx() + 1).join("/")}/`;
                      const isLast = () => idx() === prefixParts().length - 1;
                      return (
                        <>
                          <ChevronRight class="btn-icon crumb-sep" />
                          <span
                            class={`crumb${isLast() ? " current" : ""}`}
                            onClick={() => {
                              if (!isLast()) props.onNavigateFolder(b(), target());
                            }}
                          >
                            {part}
                          </span>
                        </>
                      );
                    }}
                  </For>
                </>
              )}
            </Show>
          </nav>

          <span class="stats-pill">
            {props.bucket
              ? `${props.folderCount} folders · ${props.fileCount} files`
              : `${props.bucketCount} buckets`}
          </span>
        </div>
      </Show>
    </header>
  );
}
