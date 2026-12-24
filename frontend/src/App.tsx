import { Show, createMemo, createSignal, onCleanup, onMount } from "solid-js";
import {
  IMAGE_EXT,
  UnauthorizedError,
  deleteFolder,
  deleteObject,
  getAuthStatus,
  getBucketSummary,
  listBuckets,
  listObjects,
  logout,
  putObject,
} from "./api";
import { BucketGrid } from "./components/BucketGrid";
import { Header } from "./components/Header";
import { LoginView } from "./components/LoginView";
import { ModalViewer } from "./components/ModalViewer";
import { ObjectBrowser } from "./components/ObjectBrowser";
import { collectDroppedEntries, type UploadEntry } from "./lib/upload";
import type {
  BucketInfo,
  BucketSummary,
  ModalState,
  ObjectItem,
  ViewMode,
} from "./types";

export function App() {
  const [authEnabled, setAuthEnabled] = createSignal(false);
  const [authenticated, setAuthenticated] = createSignal(false);
  const [readOnly, setReadOnly] = createSignal(true);
  const [appTitle, setAppTitle] = createSignal("S3 Browser");
  const [initError, setInitError] = createSignal<string | null>(null);
  const [loading, setLoading] = createSignal(true);

  const [bucket, setBucket] = createSignal<string | null>(null);
  const [prefix, setPrefix] = createSignal("");
  const [buckets, setBuckets] = createSignal<BucketInfo[]>([]);
  const [bucketSummaries, setBucketSummaries] = createSignal<
    Record<string, BucketSummary>
  >({});
  const [folders, setFolders] = createSignal<string[]>([]);
  const [files, setFiles] = createSignal<ObjectItem[]>([]);
  const [nextToken, setNextToken] = createSignal<string | null>(null);
  const [loadingMore, setLoadingMore] = createSignal(false);
  const [viewError, setViewError] = createSignal<string | null>(null);

  const [filter, setFilter] = createSignal("");
  const [newestFirst, setNewestFirst] = createSignal(true);
  const [view, setView] = createSignal<ViewMode>(
    (localStorage.getItem("ls3c_view") as ViewMode) || "grid"
  );
  const [uploadStatus, setUploadStatus] = createSignal<string | null>(null);
  const [modal, setModal] = createSignal<ModalState>({ kind: "none" });
  const [dropActive, setDropActive] = createSignal(false);

  const handleUnauthorized = () => {
    setAuthenticated(false);
  };

  const syncUrl = (nextBucket: string | null, nextPrefix: string, replace = false) => {
    const params = new URLSearchParams();
    if (nextBucket) params.set("bucket", nextBucket);
    if (nextBucket && nextPrefix) params.set("prefix", nextPrefix);
    const qs = params.toString();
    const target = qs ? `?${qs}` : location.pathname;
    if (replace) history.replaceState(null, "", target);
    else history.pushState(null, "", target);
  };

  let summaryRunId = 0;

  const loadBucketSummaries = async (list: BucketInfo[], runId: number) => {
    let idx = 0;
    const workers = Array.from({ length: Math.min(4, list.length) }, async () => {
      while (idx < list.length) {
        if (runId !== summaryRunId) return;
        const b = list[idx++];
        try {
          const summary = await getBucketSummary(b.name, handleUnauthorized);
          if (runId !== summaryRunId) return;
          setBucketSummaries((prev) => ({ ...prev, [b.name]: summary }));
        } catch (err) {
          if (err instanceof UnauthorizedError) return;
        }
      }
    });
    await Promise.all(workers);
  };

  const openBuckets = async (skipPush = false) => {
    const runId = ++summaryRunId;
    setBucket(null);
    setPrefix("");
    setFilter("");
    setViewError(null);
    setBucketSummaries({});
    if (!skipPush) syncUrl(null, "");
    setLoading(true);
    try {
      const list = await listBuckets(handleUnauthorized);
      setBuckets(list);
      void loadBucketSummaries(list, runId);
    } catch (err) {
      if (!(err instanceof UnauthorizedError)) {
        setViewError(err instanceof Error ? err.message : "Failed to load buckets");
      }
    } finally {
      setLoading(false);
    }
  };

  const openFolder = async (
    targetBucket: string,
    targetPrefix = "",
    appendToken: string | null = null,
    skipPush = false
  ) => {
    const isAppend = appendToken !== null;
    if (!isAppend) {
      setBucket(targetBucket);
      setPrefix(targetPrefix);
      setFilter("");
      setViewError(null);
      if (!skipPush) syncUrl(targetBucket, targetPrefix);
      setLoading(true);
    } else {
      setLoadingMore(true);
    }

    try {
      const data = await listObjects(
        targetBucket,
        targetPrefix,
        appendToken,
        handleUnauthorized
      );
      if (isAppend) {
        setFolders((prev) => [...prev, ...data.folders]);
        setFiles((prev) => [...prev, ...data.files]);
      } else {
        setFolders(data.folders);
        setFiles(data.files);
      }
      setNextToken(data.next_token || null);
    } catch (err) {
      if (!(err instanceof UnauthorizedError)) {
        setViewError(err instanceof Error ? err.message : "Failed to load objects");
      }
    } finally {
      setLoading(false);
      setLoadingMore(false);
    }
  };

  const restoreFromUrl = async () => {
    const params = new URLSearchParams(location.search);
    const b = params.get("bucket");
    const p = params.get("prefix") || "";
    if (b) {
      await openFolder(b, p, null, true);
    } else {
      await openBuckets(true);
    }
  };

  const filteredFolders = createMemo(() => {
    const q = filter().trim().toLowerCase();
    const p = prefix();
    return q
      ? folders().filter((item) => item.slice(p.length).toLowerCase().includes(q))
      : folders();
  });

  const filteredFiles = createMemo(() => {
    const q = filter().trim().toLowerCase();
    const base = q
      ? files().filter((f) => f.name.toLowerCase().includes(q))
      : [...files()];
    if (newestFirst()) {
      base.sort((a, b) =>
        (b.last_modified || "").localeCompare(a.last_modified || "")
      );
    }
    return base;
  });

  const visibleImages = createMemo(() =>
    filteredFiles().filter((f) => IMAGE_EXT.test(f.name))
  );

  const handleUploadEntries = async (entries: UploadEntry[]) => {
    const b = bucket();
    if (!entries.length || !b || readOnly()) return;
    try {
      for (let i = 0; i < entries.length; i++) {
        const { file, relPath } = entries[i];
        setUploadStatus(`Uploading ${i + 1}/${entries.length}...`);
        const key = prefix() + relPath.replace(/^\/+/, "");
        await putObject(
          b,
          key,
          file,
          file.type || "application/octet-stream",
          handleUnauthorized
        );
      }
      await openFolder(b, prefix(), null, true);
    } catch (err) {
      if (!(err instanceof UnauthorizedError)) {
        alert(err instanceof Error ? err.message : "Upload failed");
      }
    } finally {
      setUploadStatus(null);
    }
  };

  const handleNewFolder = async () => {
    const b = bucket();
    if (!b || readOnly()) return;
    const raw = prompt("New folder name:");
    if (!raw) return;
    const name = raw.trim().replace(/^\/+|\/+$/g, "");
    if (!name) return;
    try {
      await putObject(
        b,
        `${prefix()}${name}/`,
        new Blob([]),
        "application/octet-stream",
        handleUnauthorized
      );
      await openFolder(b, prefix(), null, true);
    } catch (err) {
      if (!(err instanceof UnauthorizedError)) {
        alert(err instanceof Error ? err.message : "Failed to create folder");
      }
    }
  };

  const handleDelete = async (item: ObjectItem) => {
    const b = bucket();
    if (!b || readOnly()) return;
    if (!confirm(`Delete "${item.name}"?`)) return;
    try {
      await deleteObject(b, item.key, handleUnauthorized);
      setModal({ kind: "none" });
      await openFolder(b, prefix(), null, true);
    } catch (err) {
      if (!(err instanceof UnauthorizedError)) {
        alert(err instanceof Error ? err.message : "Delete failed");
      }
    }
  };

  const handleDeleteFolder = async (folderPrefix: string) => {
    const b = bucket();
    if (!b || readOnly()) return;
    const name =
      folderPrefix.slice(prefix().length).replace(/\/$/, "") || folderPrefix;
    if (!confirm(`Delete folder "${name}" and all its contents?`)) return;
    try {
      await deleteFolder(b, folderPrefix, handleUnauthorized);
      await openFolder(b, prefix(), null, true);
    } catch (err) {
      if (!(err instanceof UnauthorizedError)) {
        alert(err instanceof Error ? err.message : "Delete folder failed");
      }
    }
  };

  const stepLightbox = (delta: number) => {
    const m = modal();
    const imgs = visibleImages();
    if (m.kind !== "lightbox" || !imgs.length) return;
    setModal({
      kind: "lightbox",
      index: (m.index + delta + imgs.length) % imgs.length,
    });
  };

  // Drag-and-drop upload handlers
  let dragDepth = 0;
  const canDropUpload = () => authenticated() && bucket() !== null && !readOnly();
  const hasDraggedFiles = (e: DragEvent) =>
    Array.from(e.dataTransfer?.types || []).includes("Files");

  const onDragEnter = (e: DragEvent) => {
    if (!canDropUpload() || !hasDraggedFiles(e)) return;
    e.preventDefault();
    dragDepth += 1;
    setDropActive(true);
  };
  const onDragOver = (e: DragEvent) => {
    if (!canDropUpload() || !hasDraggedFiles(e)) return;
    e.preventDefault();
  };
  const onDragLeave = (e: DragEvent) => {
    if (!canDropUpload() || !hasDraggedFiles(e)) return;
    dragDepth = Math.max(0, dragDepth - 1);
    if (dragDepth === 0) setDropActive(false);
  };
  const onDrop = async (e: DragEvent) => {
    if (!canDropUpload() || !hasDraggedFiles(e)) return;
    e.preventDefault();
    dragDepth = 0;
    setDropActive(false);
    const entries = await collectDroppedEntries(e.dataTransfer);
    await handleUploadEntries(entries);
  };

  const onPopState = () => {
    if (authenticated()) restoreFromUrl();
  };

  onMount(async () => {
    document.addEventListener("dragenter", onDragEnter);
    document.addEventListener("dragover", onDragOver);
    document.addEventListener("dragleave", onDragLeave);
    document.addEventListener("drop", onDrop);
    window.addEventListener("popstate", onPopState);

    try {
      const status = await getAuthStatus();
      setAuthEnabled(status.auth_enabled);
      setAuthenticated(status.authenticated);
      setReadOnly(status.read_only !== false);
      const title = status.app_title || "S3 Browser";
      setAppTitle(title);
      document.title = title;
      if (status.authenticated) {
        await restoreFromUrl();
      } else {
        setLoading(false);
      }
    } catch {
      setInitError("Failed to connect to server.");
      setLoading(false);
    }
  });

  onCleanup(() => {
    document.removeEventListener("dragenter", onDragEnter);
    document.removeEventListener("dragover", onDragOver);
    document.removeEventListener("dragleave", onDragLeave);
    document.removeEventListener("drop", onDrop);
    window.removeEventListener("popstate", onPopState);
  });

  return (
    <>
      <Header
        appTitle={appTitle()}
        authenticated={authenticated()}
        authEnabled={authEnabled()}
        readOnly={readOnly()}
        bucket={bucket()}
        prefix={prefix()}
        filter={filter()}
        view={view()}
        newestFirst={newestFirst()}
        uploadStatus={uploadStatus()}
        bucketCount={buckets().length}
        folderCount={filteredFolders().length}
        fileCount={filteredFiles().length}
        onBrandClick={() => {
          if (authenticated()) openBuckets();
        }}
        onNavigateFolder={(b, p) => openFolder(b, p)}
        onFilterChange={setFilter}
        onViewChange={(v) => {
          setView(v);
          localStorage.setItem("ls3c_view", v);
        }}
        onToggleSort={() => setNewestFirst((v) => !v)}
        onUploadEntries={handleUploadEntries}
        onNewFolder={handleNewFolder}
        onLogout={async () => {
          await logout();
          setAuthenticated(false);
        }}
      />

      <main>
        <Show when={!initError()} fallback={<div class="empty">{initError()}</div>}>
          <Show
            when={authenticated()}
            fallback={
              <Show when={!loading()} fallback={<div class="empty">Loading...</div>}>
                <LoginView
                  onSuccess={async () => {
                    setAuthenticated(true);
                    await restoreFromUrl();
                  }}
                />
              </Show>
            }
          >
            <Show
              when={!loading()}
              fallback={<div class="empty">Loading...</div>}
            >
              <Show
                when={!viewError()}
                fallback={<div class="empty">{viewError()}</div>}
              >
                <Show
                  when={bucket()}
                  fallback={
                    <BucketGrid
                      buckets={buckets()}
                      summaries={bucketSummaries()}
                      view={view()}
                      onOpenBucket={(b) => openFolder(b, "")}
                    />
                  }
                >
                  {(b) => (
                    <ObjectBrowser
                      bucket={b()}
                      prefix={prefix()}
                      folders={filteredFolders()}
                      files={filteredFiles()}
                      images={visibleImages()}
                      filter={filter()}
                      view={view()}
                      readOnly={readOnly()}
                      nextToken={nextToken()}
                      loadingMore={loadingMore()}
                      onOpenFolder={(p) => openFolder(b(), p)}
                      onOpenLightbox={(idx) =>
                        setModal({ kind: "lightbox", index: idx })
                      }
                      onOpenMedia={(item, mediaKind) =>
                        setModal({ kind: "media", item, mediaKind })
                      }
                      onOpenDoc={(item, docKind) =>
                        setModal({ kind: "doc", item, docKind })
                      }
                      onOpenMeta={(item) => setModal({ kind: "meta", item })}
                      onDelete={handleDelete}
                      onDeleteFolder={handleDeleteFolder}
                      onLoadMore={() => {
                        const tok = nextToken();
                        if (tok) openFolder(b(), prefix(), tok, true);
                      }}
                    />
                  )}
                </Show>
              </Show>
            </Show>
          </Show>
        </Show>
      </main>

      <div class={`drop-overlay${dropActive() ? " active" : ""}`}>
        Drop files or folders to upload to{" "}
        {prefix() ? `${bucket()}/${prefix()}` : bucket()}
      </div>

      <Show when={bucket()}>
        {(b) => (
          <ModalViewer
            bucket={b()}
            modal={modal()}
            images={visibleImages()}
            readOnly={readOnly()}
            onClose={() => setModal({ kind: "none" })}
            onStepLightbox={stepLightbox}
            onDelete={handleDelete}
            onUnauthorized={handleUnauthorized}
          />
        )}
      </Show>
    </>
  );
}
