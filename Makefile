IMAGE_NAME ?= ls3c
TAG ?= latest
PLATFORMS ?= linux/amd64,linux/arm64
GHCR_OWNER ?= arshilhapani
GH_IMAGE ?= ghcr.io/$(GHCR_OWNER)/$(IMAGE_NAME):$(TAG)
DOCKERFILE_PATH ?= Dockerfile

.PHONY: run frontend-build test build-docker push-image-to-ghcr

run:
	@cargo run

frontend-build:
	@cd frontend && bun run typecheck && bun run build

test:
	@cargo fmt -- --check
	@cargo clippy --all-targets --all-features -- -D warnings
	@cargo test

build-docker:
	@echo "Building local Docker image $(IMAGE_NAME):$(TAG)..."
	@docker buildx build --load -f $(DOCKERFILE_PATH) -t $(IMAGE_NAME):$(TAG) .

push-image-to-ghcr:
	@echo "Building and pushing multi-arch image $(GH_IMAGE) ($(PLATFORMS))..."
	@docker buildx build --platform $(PLATFORMS) \
		-f $(DOCKERFILE_PATH) \
		-t $(GH_IMAGE) \
		--push .
