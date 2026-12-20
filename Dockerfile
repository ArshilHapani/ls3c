# Stage 1: Build release binary
FROM rust:1-bookworm AS builder

WORKDIR /app
COPY Cargo.toml Cargo.lock* ./
# Pre-cache dependencies
RUN mkdir src && echo "fn main() {}" > src/main.rs && cargo build --release && rm -rf src

COPY src ./src
COPY static ./static
RUN touch src/main.rs && cargo build --release

# Stage 2: Minimal runtime image
FROM gcr.io/distroless/cc-debian12:nonroot

WORKDIR /app
COPY --from=builder /app/target/release/ls3c /usr/local/bin/ls3c

EXPOSE 8080
ENV BIND_ADDR=0.0.0.0:8080

HEALTHCHECK --interval=30s --timeout=3s --start-period=5s --retries=3 \
  CMD ["/usr/local/bin/ls3c", "--healthcheck"]

ENTRYPOINT ["/usr/local/bin/ls3c"]
