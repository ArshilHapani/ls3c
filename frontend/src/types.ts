export type ViewMode = "grid" | "compact" | "list";

export interface AuthStatus {
  auth_enabled: boolean;
  authenticated: boolean;
  app_title: string;
  read_only: boolean;
}

export interface BucketInfo {
  name: string;
  creation_date: string | null;
}

export interface BucketSummary {
  bucket: string;
  object_count: number;
  total_bytes: number;
  truncated: boolean;
}

export interface ObjectItem {
  key: string;
  name: string;
  size: number;
  last_modified: string | null;
  etag: string | null;
}

export interface ListObjectsResult {
  bucket: string;
  prefix: string;
  folders: string[];
  files: ObjectItem[];
  next_token: string | null;
}

export interface ObjectMetadata {
  bucket: string;
  key: string;
  content_type: string | null;
  content_length: number | null;
  last_modified: string | null;
  etag: string | null;
  storage_class: string | null;
  metadata: Record<string, string>;
}

export type ModalState =
  | { kind: "none" }
  | { kind: "lightbox"; index: number }
  | { kind: "media"; item: ObjectItem; mediaKind: "video" | "audio" }
  | { kind: "doc"; item: ObjectItem; docKind: "pdf" | "text" }
  | { kind: "meta"; item: ObjectItem };
