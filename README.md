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

**ls3c** compiles into a single static-asset-embedded Rust binary with no database and no Node.js runtime in production. The SolidJS + TypeScript frontend is bundled into `static/index.html` at build time, and all S3 traffic is proxied server-side so your storage endpoints and credentials are never exposed to the browser.

## Features

- **Single Binary & Tiny Footprint:** Modular SolidJS (`@kobalte/core` + `lucide-solid`) frontend compiled into a self-contained `static/index.html` and embedded directly into the Rust binary. Multi-stage `Dockerfile` produces a minimal `distroless` runtime image.
- **Universal S3 Compatibility:** Works with AWS S3, Cloudflare R2, MinIO, Backblaze B2, Garage, RustFS, and any S3-compatible provider.
- **Zero-Buffering Streaming & Media Seeking:** Streams objects directly from S3 with `Range` (`206 Partial Content`) and `ETag` / `If-None-Match` (`304 Not Modified`) support for smooth video/audio playback and caching.
- **Bounded On-the-Fly Thumbnails:** Generates JPEG thumbnails on demand behind a `Semaphore` (`THUMB_CONCURRENCY`) with a `256 MiB` decode memory limit, paired with a bounded-concurrency frontend loader (`IntersectionObserver`, shimmer skeletons, and automatic retries).
- **Optional Stateless Authentication:**
  - HMAC-SHA256 signed `HttpOnly` cookies with sliding refresh (>50% TTL).
  - Constant-time credential verification (`AUTH_PASSWORD`) or Argon2id (`AUTH_PASSWORD_HASH`).
  - Built-in per-IP rate limiting on `/api/login`.
- **Mobile-First Dark PWA:** Responsive **Grid**, **Compact**, and **List** views, URL state preservation (`?bucket=...&prefix=...`), in-folder filter, inline text/PDF/media preview, iOS Safari *Add to Home Screen* support, and a full-screen image viewer with compressed `w=1200` preview (+ **Original** toggle), zoom (wheel / pinch / double-tap / buttons / keyboard) with pan, image counter, neighbour preloading, fullscreen, swipe/keyboard navigation, and Web Share / download.
- **Optional Write Mode:** Set `READ_ONLY=false` to enable file uploads and object deletion directly from the UI.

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

### Option 2: Docker Build & Run

```sh
docker build -t ls3c .
docker run -d \
  --name ls3c \
  -p 8080:8080 \
  --env-file .env \
  --memory=256m \
  ls3c
```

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
| `THUMB_CONCURRENCY` | `2` | Max concurrent thumbnail resize jobs |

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
