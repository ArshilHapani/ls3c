import type {
  AuthStatus,
  BucketInfo,
  BucketSummary,
  ListObjectsResult,
  ObjectMetadata,
} from "./types";

export const IMAGE_EXT = /\.(png|jpe?g|webp|gif|bmp|avif|svg)$/i;
export const VIDEO_EXT = /\.(mp4|webm|mov|m4v)$/i;
export const AUDIO_EXT = /\.(mp3|wav|ogg|m4a|flac|aac)$/i;
export const TEXT_EXT = /\.(txt|md|json|yaml|yml|log|csv|xml|toml|ini|conf|sh|py|rs|js|ts|css|html)$/i;
export const PDF_EXT = /\.pdf$/i;

export class UnauthorizedError extends Error {
  constructor() {
    super("Unauthorized");
  }
}

export function fmtBytes(bytes: number | null | undefined): string {
  if (bytes == null || bytes < 0) return "";
  const units = ["B", "KB", "MB", "GB", "TB"];
  let n = bytes;
  let i = 0;
  while (n >= 1024 && i < units.length - 1) {
    n /= 1024;
    i += 1;
  }
  return `${n >= 10 || i === 0 ? n.toFixed(0) : n.toFixed(1)} ${units[i]}`;
}

export function fmtDate(iso: string | null | undefined): string {
  if (!iso) return "";
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return "";
  return d.toLocaleDateString(undefined, {
    year: "numeric",
    month: "short",
    day: "numeric",
  });
}

export function objectUrl(bucket: string, key: string, download = false): string {
  const p = new URLSearchParams({ key });
  if (download) p.set("download", "true");
  return `/api/object/${encodeURIComponent(bucket)}?${p}`;
}

export function thumbUrl(
  bucket: string,
  key: string,
  w = 400,
  v?: string
): string {
  const p = new URLSearchParams({ key, w: String(w) });
  if (v) p.set("v", v);
  return `/api/thumb/${encodeURIComponent(bucket)}?${p}`;
}

export async function apiFetch(
  url: string,
  opts: RequestInit = {},
  onUnauthorized?: () => void
): Promise<Response> {
  const res = await fetch(url, { credentials: "same-origin", ...opts });
  if (res.status === 401) {
    onUnauthorized?.();
    throw new UnauthorizedError();
  }
  if (!res.ok) {
    let msg = `HTTP ${res.status}`;
    try {
      const body = await res.json();
      if (body && body.error) msg = body.error;
    } catch {
      // ignore non-JSON error body
    }
    throw new Error(msg);
  }
  return res;
}

export async function getAuthStatus(): Promise<AuthStatus> {
  const res = await fetch("/api/auth/status", { credentials: "same-origin" });
  if (!res.ok) throw new Error(`HTTP ${res.status}`);
  return res.json();
}

export async function login(username: string, password: string): Promise<void> {
  const res = await fetch("/api/login", {
    method: "POST",
    credentials: "same-origin",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ username, password }),
  });
  if (!res.ok) {
    let msg = `HTTP ${res.status}`;
    try {
      const body = await res.json();
      if (body && body.error) msg = body.error;
    } catch {
      // ignore
    }
    throw new Error(msg);
  }
}

export async function logout(): Promise<void> {
  await fetch("/api/logout", { method: "POST", credentials: "same-origin" });
}

export async function listBuckets(onUnauthorized?: () => void): Promise<BucketInfo[]> {
  const res = await apiFetch("/api/buckets", {}, onUnauthorized);
  return res.json();
}

export async function getBucketSummary(
  bucket: string,
  onUnauthorized?: () => void
): Promise<BucketSummary> {
  const res = await apiFetch(
    `/api/summary/${encodeURIComponent(bucket)}`,
    {},
    onUnauthorized
  );
  return res.json();
}

export async function listObjects(
  bucket: string,
  prefix: string,
  token: string | null,
  onUnauthorized?: () => void
): Promise<ListObjectsResult> {
  const params = new URLSearchParams();
  if (prefix) params.set("prefix", prefix);
  if (token) params.set("token", token);
  const res = await apiFetch(
    `/api/buckets/${encodeURIComponent(bucket)}?${params}`,
    {},
    onUnauthorized
  );
  return res.json();
}

export async function getObjectMeta(
  bucket: string,
  key: string,
  onUnauthorized?: () => void
): Promise<ObjectMetadata> {
  const params = new URLSearchParams({ key });
  const res = await apiFetch(
    `/api/meta/${encodeURIComponent(bucket)}?${params}`,
    {},
    onUnauthorized
  );
  return res.json();
}

export async function putObject(
  bucket: string,
  key: string,
  body: BodyInit,
  contentType: string,
  onUnauthorized?: () => void
): Promise<void> {
  const params = new URLSearchParams({ key });
  await apiFetch(
    `/api/object/${encodeURIComponent(bucket)}?${params}`,
    {
      method: "POST",
      headers: { "Content-Type": contentType },
      body,
    },
    onUnauthorized
  );
}

export async function deleteObject(
  bucket: string,
  key: string,
  onUnauthorized?: () => void
): Promise<void> {
  const params = new URLSearchParams({ key });
  await apiFetch(
    `/api/object/${encodeURIComponent(bucket)}?${params}`,
    { method: "DELETE" },
    onUnauthorized
  );
}

export async function deleteFolder(
  bucket: string,
  prefix: string,
  onUnauthorized?: () => void
): Promise<void> {
  const params = new URLSearchParams({ prefix });
  await apiFetch(
    `/api/folder/${encodeURIComponent(bucket)}?${params}`,
    { method: "DELETE" },
    onUnauthorized
  );
}
