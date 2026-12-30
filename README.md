<p align="center">
  <img src="assets/ls3c.png" alt="ls3c logo" width="120" />
</p>

<h1 align="center">ls3c</h1>

<p align="center">
  A lightweight, general-purpose, self-hosted S3-compatible web client written in Rust.
</p>

<p align="center">
  <a href="LICENSE"><img src="assets/license-mit.svg" alt="MIT License" /></a>
</p>

---

**ls3c** compiles into a single static-asset-embedded Rust binary with no external database and no Node.js runtime in production. The SolidJS + TypeScript frontend is bundled into `static/index.html` at build time, and it includes an optional embedded [redb](https://docs.rs/redb) cache (metadata, thumbnails and images) that is **on by default** (set `CACHE_ENABLED=false` to disable it — see [Cache](#cache-embedded-redb-on-by-default)). All S3 traffic is proxied server-side so your storage endpoints and credentials are never exposed to the browser.

## Features

- **Single Binary & Tiny Footprint:** Modular SolidJS (`@kobalte/core` + `lucide-solid`) frontend compiled into a self-contained `static/index.html` and embedded directly into the Rust binary. Multi-stage `Dockerfile` produces a minimal `distroless` runtime image.
- **Universal S3 Compatibility:** Works with AWS S3, Cloudflare R2, MinIO, Backblaze B2, Garage, RustFS, and any S3-compatible provider.
- **Embedded Cache (On by Default):** Bucket list, object listings, and object head metadata are cached in an embedded pure-Rust [redb](https://docs.rs/redb) file behind a pluggable storage-adapter trait, cutting repetitive S3 calls when browsing. Thumbnail bytes and full image bytes (up to `CACHE_IMAGE_MAX_MB` per image) are cached too, keyed by the object's S3 ETag/metadata so they are invalidated **only when the object's metadata changes in S3** — no TTL expiry while unchanged. Metadata entries use a short TTL (60s by default) and everything is invalidated immediately on uploads/deletes made through ls3c. Fully optional — `CACHE_ENABLED=false` turns it off. Credentials are never cached.
- **Zero-Buffering Streaming & Media Seeking:** Streams objects directly from S3 with `Range` (`206 Partial Content`) and `ETag` / `If-None-Match` (`304 Not Modified`) support for smooth video/audio playback and caching.
- **Bounded On-the-Fly Thumbnails:** Generates JPEG thumbnails on demand with source downloads and decode/resize bounded separately (`THUMB_FETCH_CONCURRENCY` / `THUMB_CONCURRENCY`) and a `256 MiB` decode memory limit, duplicate requests coalesced onto one generation, and lightbox previews on their own decode lane so they never queue behind a grid. The grid loads thumbnails viewport-first with bounded client concurrency, shimmer skeletons, and automatic retries; the preview retries, then falls back to a smaller cached thumbnail with a notice and Retry / Open original actions.
- **Optional Stateless Authentication:**
  - HMAC-SHA256 signed `HttpOnly` cookies with sliding refresh (>50% TTL).
  - Constant-time credential verification (`AUTH_PASSWORD`) or Argon2id (`AUTH_PASSWORD_HASH`).
  - Built-in per-IP rate limiting on `/api/login`.
- **Mobile-First Dark PWA:** Responsive **Grid**, **Compact**, and **List** views, URL state preservation (`?bucket=...&prefix=...`), in-folder filter, inline text/PDF/media preview, iOS Safari *Add to Home Screen* support, and a full-screen image viewer with compressed `w=1200` preview (+ **Original** toggle), zoom (wheel / pinch / double-tap / buttons / keyboard) with pan, image counter, neighbour preloading, fullscreen, swipe/keyboard navigation, and Web Share / download.
- **Optional Write Mode:** Set `READ_ONLY=false` to enable file uploads and object deletion directly from the UI.

## Demo

<video src="https://xxvhqp2o8x.ufs.sh/f/dgPRuTNGtuq8UtKgzbvMlPLJGibEdVgfSnBH3awZpqKcr50A" controls muted playsinline width="100%"></video>

[Watch Demo](https://xxvhqp2o8x.ufs.sh/f/dgPRuTNGtuq8UtKgzbvMlPLJGibEdVgfSnBH3awZpqKcr50A)

## Screenshots

**Files Grid & Thumbnails**

![Files](assets/screenshots/Files.png)

**Folder Navigation**

![Folders](assets/screenshots/Folders.png)

**Sign In**

![Login](assets/screenshots/Login.png)

---

## Installation & Quick Start

### Option 1: Docker Compose (Recommended)

1. Copy the example environment file and edit your S3 and auth settings:
   ```sh
   cp .env.example .env
   ```
2. Generate a strong session secret if authentication is enabled:
   ```sh
   openssl rand -base64 32
   ```
3. Start the container:
   ```sh
   docker compose up -d --build
   ```
4. Open `http://localhost:8080` in your browser.

The provided `docker-compose.yml` stores the embedded cache file on a named
volume (`ls3c-cache`, mounted at `/data`) so it survives container recreation
even with the read-only root filesystem.

### Option 2: Docker Build & Run

```sh
docker build -t ls3c .
docker run -d \
  --name ls3c \
  -p 8080:8080 \
  --env-file .env \
  -e CACHE_PATH=/data/ls3c-cache.redb \
  -v ls3c-cache:/data \
  --memory=256m \
  ls3c
```

The `-v` volume keeps the default-on embedded cache persistent. Without a
writable cache location ls3c still runs — it logs a warning and falls back
to live S3 calls (or set `CACHE_ENABLED=false` to opt out explicitly).

### Option 3: Build from Source (Cargo / Make)

Requires Rust (stable, edition 2024). If `frontend/node_modules` is present (via `bun install` in `frontend/`), `build.rs` automatically rebuilds the SolidJS frontend during `cargo run` / `cargo build`:

```sh
cargo run
# or
cargo build --release
./target/release/ls3c
```

### Multi-Arch Docker & GHCR Push (`Makefile`)

```sh
make build-docker
make push-image-to-ghcr GHCR_OWNER=your-username TAG=latest
```

---

## Configuration

All configuration is read from environment variables with sensible defaults:

### Server & UI

| Variable | Default | Description |
| --- | --- | --- |
| `BIND_ADDR` | `0.0.0.0:8080` | Socket address to listen on |
| `APP_TITLE` | `S3 Browser` | Title shown in the header and browser tab |

### S3 Storage

| Variable | Default | Description |
| --- | --- | --- |
| `S3_ENDPOINT` | *(unset)* | Custom S3 endpoint URL (uses AWS S3 if unset) |
| `S3_REGION` | `us-east-1` | S3 region |
| `S3_ACCESS_KEY` | *(unset)* | Access key ID (falls back to AWS SDK credential chain if unset) |
| `S3_ACCESS_SECRET` | *(unset)* | Secret access key (paired with `S3_ACCESS_KEY`) |
| `S3_FORCE_PATH_STYLE` | `true` if `S3_ENDPOINT` is set, else `false` | Force path-style S3 requests |
| `S3_BUCKETS` | *(unset)* | Comma-separated bucket list for scoped keys without `ListBuckets` permission |
| `READ_ONLY` | `true` | Enforce read-only mode (set `false` to enable upload/delete) |
| `THUMB_CONCURRENCY` | `2` | Max concurrent thumbnail decode/resize jobs (lightbox previews get one additional dedicated slot) |
| `THUMB_FETCH_CONCURRENCY` | `6` | Max concurrent source-image downloads for thumbnail generation (bounded separately from decode, so a resize slot is never held across a multi-MB S3 download) |

### Cache (Embedded redb, On by Default)

The cache storage adapter is **optional and pluggable**, and it is **enabled
by default**. It uses [redb](https://docs.rs/redb), a pure-Rust embedded
key-value store in a single file — no external database process, and no
heavy C++ dependency (the reason redb was chosen over RocksDB for this
single-binary client).

| Variable | Default | Description |
| --- | --- | --- |
| `CACHE_ENABLED` | `true` | Embedded cache on/off. Set `false` to disable completely and always call S3 live |
| `CACHE_PATH` | `ls3c-cache.redb` | Cache file path (Docker Compose sets `/data/ls3c-cache.redb` on a named volume) |
| `CACHE_TTL_SECS` | `60` | Seconds a cached metadata response stays fresh |
| `CACHE_MAX_MB` | `512` | Total cap (MiB) for cached thumbnail/image blobs; oldest entries are evicted first |
| `CACHE_MEM_MB` | `32` | Cap (MiB) for `redb`'s in-memory page cache (previously defaulted to 1 GiB) |
| `CACHE_IDLE_UNLOAD_SECS` | `120` | Seconds of inactivity before unloading the in-memory `redb` cache handle and returning freed heap memory to the OS (`0` disables idle unloading) |
| `CACHE_IMAGE_MAX_MB` | `25` | Per-image cap (MiB) for caching full image bytes; larger images stream uncached (thumbnails are always cacheable) |

What is cached: the bucket list, object listings (per bucket/prefix/
continuation token), and object head metadata — as JSON, scoped by a
fingerprint of the configured endpoint/region/access-key so different
backends or accounts never share entries. Thumbnail bytes and full image
bytes (images up to `CACHE_IMAGE_MAX_MB`; larger images and non-image
objects stream uncached as before) are cached as blobs in the same file.
Credentials and secrets are **never** cached.

Freshness: metadata entries expire after `CACHE_TTL_SECS`, and
uploads/deletes made through ls3c invalidate the affected bucket's
listings, object metadata, and that object's thumbnail/image blobs
immediately. Thumbnail/image blobs have **no TTL**: their keys embed the
object's version metadata (ETag, or last-modified + size when no ETag is
available), so cached bytes are served only while the object's S3
metadata is unchanged and are invalidated only when that metadata
changes — a changed object produces a new key, fresh bytes are fetched,
and the orphaned entry is reclaimed by eviction. Before serving cached
bytes, ls3c validates the current metadata through the metadata cache,
so a change made outside ls3c is picked up once that metadata refreshes
(within `CACHE_TTL_SECS`); unchanged metadata never expires the bytes.
Blob storage is bounded by `CACHE_MAX_MB` with oldest-first eviction.
Cache failures never break requests: any cache error is treated as a miss
and the live S3 call is made instead. Deleting the cache file is always
safe; it is rebuilt on demand.

### Authentication (Optional)

If `AUTH_USERNAME` and `AUTH_PASSWORD` / `AUTH_PASSWORD_HASH` are unset, authentication is disabled and a warning is logged at startup.

| Variable | Default | Description |
| --- | --- | --- |
| `AUTH_USERNAME` | *(unset)* | Login username |
| `AUTH_PASSWORD` | *(unset)* | Plaintext password (for simple setups) |
| `AUTH_PASSWORD_HASH` | *(unset)* | Argon2id password hash (takes precedence over `AUTH_PASSWORD`) |
| `AUTH_SESSION_SECRET` | *(random at startup)* | 32+ byte secret for HMAC-SHA256 cookies |
| `AUTH_SESSION_TTL_DAYS` | `30` | Persistent cookie lifetime in days |
| `AUTH_COOKIE_SECURE` | `auto` | `auto` (checks `X-Forwarded-Proto: https`), `true`, or `false` |

---

## Reverse Proxy Setup

`ls3c` is designed to sit behind Nginx, Caddy, Traefik, or Cloudflare Tunnel:

- Forward `X-Forwarded-Proto: https` so `AUTH_COOKIE_SECURE=auto` sets the `Secure` flag on session cookies.
- Forward `X-Forwarded-For` so the `/api/login` rate limiter (10 attempts/minute) tracks client IPs accurately.

### Running on Plain HTTP (Local / LAN / Short Sessions)

If you are running `ls3c` over plain `http://` (e.g., on `localhost` or a private LAN without TLS) with authentication enabled, disable the `Secure` cookie flag and optionally shorten the session lifetime:

```env
AUTH_USERNAME=admin
AUTH_PASSWORD=change-me-please
AUTH_COOKIE_SECURE=false
AUTH_SESSION_TTL_DAYS=1
```

*(With `AUTH_COOKIE_SECURE=auto`, `Secure` is also omitted automatically when `X-Forwarded-Proto: https` is absent, and setting `AUTH_COOKIE_SECURE=false` guarantees browsers accept the cookie over HTTP.)*

---

## API Endpoints

| Method & Path | Auth | Description |
| --- | --- | --- |
| `GET /` | Public | Embedded web UI |
| `GET /manifest.json` | Public | PWA manifest |
| `GET /logo.png` | Public | Embedded application icon |
| `GET /health` | Public | Healthcheck (`200 ok`) |
| `GET /api/auth/status` | Public | Auth & app title status |
| `POST /api/login` | Public | Authenticate & set persistent cookie |
| `POST /api/logout` | Public | Clear session cookie |
| `GET /api/buckets` | Protected | List accessible buckets |
| `GET /api/buckets/{bucket}?prefix=&token=` | Protected | List folders & objects |
| `GET /api/object/{bucket}?key=` | Protected | Stream object (`Range` & `ETag` supported) |
| `POST /api/object/{bucket}?key=` | Protected | Upload object (requires `READ_ONLY=false`) |
| `DELETE /api/object/{bucket}?key=` | Protected | Delete object (requires `READ_ONLY=false`) |
| `GET /api/thumb/{bucket}?key=&w=400` | Protected | On-the-fly resized thumbnail |

---

## Development

```sh
make frontend-build
make test
```

See [CONTRIBUTING.md](CONTRIBUTING.md) for contribution guidelines.

## License

Licensed under the [MIT License](LICENSE).
