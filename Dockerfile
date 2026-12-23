# Stage 1: Build SolidJS frontend (platform-independent static output, run on native host)
FROM --platform=$BUILDPLATFORM oven/bun:1-alpine AS frontend

WORKDIR /app/frontend
COPY frontend/package.json frontend/bun.lock* ./
RUN bun install --frozen-lockfile
COPY frontend/ ./
RUN mkdir -p ../static && bun run build

# Stage 2: Build release binary
FROM rust:1-bookworm AS builder

WORKDIR /app
COPY Cargo.toml Cargo.lock* build.rs ./
# Pre-cache dependencies
RUN mkdir src && echo "fn main() {}" > src/main.rs && LS3C_SKIP_FRONTEND_BUILD=1 cargo build --release && rm -rf src

COPY src ./src
COPY static ./static
COPY --from=frontend /app/static/index.html ./static/index.html
RUN touch src/main.rs && LS3C_SKIP_FRONTEND_BUILD=1 cargo build --release

# Stage 3: Minimal runtime image
FROM gcr.io/distroless/cc-debian12:nonroot

WORKDIR /app
COPY --from=builder /app/target/release/ls3c /usr/local/bin/ls3c

EXPOSE 8080
ENV BIND_ADDR=0.0.0.0:8080

HEALTHCHECK --interval=30s --timeout=3s --start-period=5s --retries=3 \
  CMD ["/usr/local/bin/ls3c", "--healthcheck"]

ENTRYPOINT ["/usr/local/bin/ls3c"]
