# syntax=docker/dockerfile:1.7
# =============================================================================
# AllSource Core - Production-Optimized Multi-Stage Dockerfile
# Optimized for: Fast cold starts, minimal image size, security
#
# Build targets (community edition — open source, Apache 2.0):
#   docker build --target runtime-community .         # Distroless, community features
#   docker build --target runtime-community-alpine .  # Alpine + HEALTHCHECK
#
# Build targets (enterprise edition — BSL 1.1):
#   docker build --target runtime .                   # Distroless, all features (default)
#   docker build --target runtime-alpine .            # Alpine + HEALTHCHECK
# =============================================================================

# Above the crate's MSRV (1.92): the image builds `analytics`, and datafusion 55 needs 1.94.
ARG RUST_VERSION=1.94
ARG ALPINE_VERSION=3.23
ARG EDITION=enterprise
ARG CORE_DEPS_IMAGE=ghcr.io/all-source-os/allsource-core-community@sha256:735073e48106cf69f61cc5481bc09f8605e8dfc7fb2e9e6f262c084d1cf3c0f5

# =============================================================================
# Stage 1: Chef - Prepare cargo-chef for dependency caching
# =============================================================================
FROM rust:${RUST_VERSION}-alpine AS chef

# make: tikv-jemalloc-sys builds jemalloc with it under the heap-profile feature.
RUN apk add --no-cache musl-dev coreutils make && \
    timeout -k 15 240 cargo install cargo-chef --locked

WORKDIR /app

FROM ${CORE_DEPS_IMAGE} AS dependency-seed

# =============================================================================
# Stage 2: Planner - Analyze dependencies
# =============================================================================
FROM chef AS planner

# Copy workspace root manifests first
COPY Cargo.toml Cargo.lock ./

# Copy the core app source
COPY apps/core/Cargo.toml apps/core/Cargo.lock* apps/core/
COPY apps/core/src apps/core/src

# Create stubs for workspace members and optional targets
# Only workspace.members need stubs — excluded crates (registry, better-auth-allsource)
# have their own Cargo.toml and are invisible to the workspace resolver.
COPY tooling/performance/Cargo.toml tooling/performance/Cargo.toml
COPY sdks/rust/Cargo.toml sdks/rust/Cargo.toml
# core_nif is a cdylib (Rustler NIF) which musl cannot produce, so we stub it
# as a plain lib to satisfy workspace resolution without triggering cdylib builds
RUN mkdir -p tooling/performance/src sdks/rust/src sdks/rust/examples \
            apps/mcp-server-elixir/native/core_nif/src \
            apps/core/benches apps/core/tests/stress_tests && \
    echo 'fn main() {}' > tooling/performance/src/main.rs && \
    echo '' > sdks/rust/src/lib.rs && \
    echo 'fn main() {}' > sdks/rust/examples/asset_projection.rs && \
    echo 'fn main() {}' > sdks/rust/examples/asserted_client.rs && \
    printf '[package]\nname = "core_nif"\nversion = "0.1.0"\nedition = "2021"\n\n[lib]\nname = "core_nif"\npath = "src/lib.rs"\n\n[dependencies]\n' \
        > apps/mcp-server-elixir/native/core_nif/Cargo.toml && \
    echo '' > apps/mcp-server-elixir/native/core_nif/src/lib.rs && \
    echo 'fn main() {}' > apps/core/benches/performance_benchmarks.rs && \
    echo 'fn main() {}' > apps/core/benches/iai.rs && \
    echo 'fn main() {}' > apps/core/tests/stress_tests/seven_day_stress.rs && \
    mkdir -p crates/allsource-prime-models/src && \
    printf '[package]\nname = "allsource-prime-models"\nversion = "0.1.0"\nedition = "2021"\n\n[lib]\npath = "src/lib.rs"\n\n[dependencies]\n' \
        > crates/allsource-prime-models/Cargo.toml && \
    echo '' > crates/allsource-prime-models/src/lib.rs && \
    cargo chef prepare --recipe-path recipe.json

# =============================================================================
# Stage 3: Builder base - Shared dependency cooking
# =============================================================================
FROM chef AS builder-deps-warm

COPY --from=dependency-seed /app/target /app/target
COPY --from=dependency-seed /usr/local/cargo/registry /usr/local/cargo/registry

# Stub the optional allsource-prime-models path dep BEFORE cook: cargo-chef
# reconstructs the workspace skeleton from recipe.json and needs this directory
# to exist (the dep is feature-gated off in the analytics build, so a stub
# suffices). Without it, cook panics "No such file or directory".
RUN mkdir -p crates/allsource-prime-models/src && \
    printf '[package]\nname = "allsource-prime-models"\nversion = "0.1.0"\nedition = "2021"\n\n[lib]\npath = "src/lib.rs"\n\n[dependencies]\n' \
        > crates/allsource-prime-models/Cargo.toml && \
    echo '' > crates/allsource-prime-models/src/lib.rs

# Cook dependencies from recipe (cached layer — recipe is version-agnostic)
# cargo-chef replaces version fields with placeholders, so version bumps in
# Cargo.toml/Cargo.lock don't invalidate this expensive layer.
COPY --from=planner /app/recipe.json recipe.json
# A dependency change that alters shared feature sets can recompile more than
# one deadline allows. Exit 124 keeps the finished units for the next phase to
# resume; any other failure stops the build. A pause kills the crates in
# flight, so the window must outlast the slowest single crate (datafusion-sql
# took ~100s at codegen-units=1). Pausable phases skip the registry export.
# This first phase also imports the seed and the chef layers, which took ~60s
# on a cold runner, so it cooks for 170s; the resume phases below start from
# the job's local cache and keep 230s of the 285s phase.
RUN timeout -k 15 170 cargo chef cook --release --recipe-path recipe.json -p allsource-core --features analytics,search-remote-embed,offsite-backup; \
    status=$?; \
    if [ "$status" -eq 124 ]; then echo "dependency cook paused at its deadline"; exit 0; fi; \
    exit "$status"

FROM builder-deps-warm AS builder-deps-resume
RUN timeout -k 15 230 cargo chef cook --release --recipe-path recipe.json -p allsource-core --features analytics,search-remote-embed,offsite-backup; \
    status=$?; \
    if [ "$status" -eq 124 ]; then echo "dependency cook paused at its deadline"; exit 0; fi; \
    exit "$status"

FROM builder-deps-resume AS builder-deps-resume2
RUN timeout -k 15 230 cargo chef cook --release --recipe-path recipe.json -p allsource-core --features analytics,search-remote-embed,offsite-backup; \
    status=$?; \
    if [ "$status" -eq 124 ]; then echo "dependency cook paused at its deadline"; exit 0; fi; \
    exit "$status"

FROM builder-deps-resume2 AS builder-deps-resume3
RUN timeout -k 15 230 cargo chef cook --release --recipe-path recipe.json -p allsource-core --features analytics,search-remote-embed,offsite-backup; \
    status=$?; \
    if [ "$status" -eq 124 ]; then echo "dependency cook paused at its deadline"; exit 0; fi; \
    exit "$status"

FROM builder-deps-resume3 AS builder-deps-resume4
RUN timeout -k 15 230 cargo chef cook --release --recipe-path recipe.json -p allsource-core --features analytics,search-remote-embed,offsite-backup; \
    status=$?; \
    if [ "$status" -eq 124 ]; then echo "dependency cook paused at its deadline"; exit 0; fi; \
    exit "$status"

FROM builder-deps-resume4 AS builder-deps-resume5
RUN timeout -k 15 230 cargo chef cook --release --recipe-path recipe.json -p allsource-core --features analytics,search-remote-embed,offsite-backup; \
    status=$?; \
    if [ "$status" -eq 124 ]; then echo "dependency cook paused at its deadline"; exit 0; fi; \
    exit "$status"

FROM builder-deps-resume5 AS builder-deps
RUN timeout -k 15 240 cargo chef cook --release --recipe-path recipe.json -p allsource-core --features analytics,search-remote-embed,offsite-backup

FROM builder-deps AS builder-base

# Now copy real manifests (version-sensitive) and set up workspace structure
COPY Cargo.toml Cargo.lock ./
COPY apps/core/Cargo.toml apps/core/
COPY tooling/performance/Cargo.toml tooling/performance/
COPY sdks/rust/Cargo.toml sdks/rust/
RUN mkdir -p apps/core/src tooling/performance/src sdks/rust/src sdks/rust/examples \
            apps/mcp-server-elixir/native/core_nif/src && \
    echo 'fn main() {}' > apps/core/src/main.rs && \
    echo 'fn main() {}' > tooling/performance/src/main.rs && \
    echo '' > sdks/rust/src/lib.rs && \
    echo 'fn main() {}' > sdks/rust/examples/asset_projection.rs && \
    echo 'fn main() {}' > sdks/rust/examples/asserted_client.rs && \
    printf '[package]\nname = "core_nif"\nversion = "0.1.0"\nedition = "2021"\n\n[lib]\nname = "core_nif"\npath = "src/lib.rs"\n\n[dependencies]\n' \
        > apps/mcp-server-elixir/native/core_nif/Cargo.toml && \
    echo '' > apps/mcp-server-elixir/native/core_nif/src/lib.rs && \
    mkdir -p crates/allsource-prime-models/src && \
    printf '[package]\nname = "allsource-prime-models"\nversion = "0.1.0"\nedition = "2021"\n\n[lib]\npath = "src/lib.rs"\n\n[dependencies]\n' \
        > crates/allsource-prime-models/Cargo.toml && \
    echo '' > crates/allsource-prime-models/src/lib.rs

# Copy actual source files for binary build
COPY apps/core/src apps/core/src
RUN mkdir -p apps/core/benches apps/core/tests/stress_tests && \
    echo 'fn main() {}' > apps/core/benches/performance_benchmarks.rs && \
    echo 'fn main() {}' > apps/core/benches/iai.rs && \
    echo 'fn main() {}' > apps/core/tests/stress_tests/seven_day_stress.rs

# =============================================================================
# Stage 3a: Builder Community - Community edition (Apache 2.0)
# =============================================================================
FROM builder-base AS builder-community-lib
RUN CARGO_BUILD_JOBS=4 timeout -k 15 240 cargo build --release -p allsource-core \
        --lib --features community,analytics,search-remote-embed

FROM builder-community-lib AS builder-community-core
# Separate binaries prevent concurrent linkers from exhausting builder memory.
RUN CARGO_BUILD_JOBS=4 RUSTC_LOG=rustc_codegen_ssa::back::link=info,rustc_codegen_ssa::back::write=info \
    timeout -k 15 255 cargo rustc --release -p allsource-core \
        --bin allsource-core --features community,analytics,search-remote-embed -- -C lto=thin -C codegen-units=16 -C llvm-args=-import-instr-limit=0
FROM builder-community-core AS builder-community-migrate
RUN CARGO_BUILD_JOBS=4 timeout -k 15 240 cargo rustc --release -p allsource-core \
        --bin allsource-migrate-storage --features community,analytics,search-remote-embed -- -C lto=thin -C codegen-units=16
FROM builder-community-migrate AS builder-community-repack
RUN CARGO_BUILD_JOBS=4 timeout -k 15 240 cargo rustc --release -p allsource-core \
        --bin allsource-repack-archive --features community,analytics,search-remote-embed -- -C lto=thin -C codegen-units=16
FROM builder-community-repack AS builder-community
RUN CARGO_BUILD_JOBS=4 timeout -k 15 240 cargo rustc --release -p allsource-core \
        --bin allsource-erase --features community,analytics,search-remote-embed -- -C lto=thin -C codegen-units=16 && \
    strip /app/target/release/allsource-core /app/target/release/allsource-migrate-storage /app/target/release/allsource-repack-archive /app/target/release/allsource-erase

# =============================================================================
# Stage 3b: Builder Enterprise - Enterprise edition (BSL 1.1)
# =============================================================================
FROM builder-base AS builder-enterprise-lib
RUN CARGO_BUILD_JOBS=4 timeout -k 15 240 cargo build --release -p allsource-core \
        --lib --features enterprise,analytics,search-remote-embed,offsite-backup

FROM builder-enterprise-lib AS builder-enterprise-core
# One binary per invocation — see the community stage for why.
RUN CARGO_BUILD_JOBS=4 RUSTC_LOG=rustc_codegen_ssa::back::link=info,rustc_codegen_ssa::back::write=info \
    timeout -k 15 255 cargo rustc --release -p allsource-core \
        --bin allsource-core --features enterprise,analytics,search-remote-embed,offsite-backup -- -C lto=thin -C codegen-units=16 -C llvm-args=-import-instr-limit=0
FROM builder-enterprise-core AS builder-enterprise-migrate
RUN CARGO_BUILD_JOBS=4 timeout -k 15 240 cargo rustc --release -p allsource-core \
        --bin allsource-migrate-storage --features enterprise,analytics,search-remote-embed,offsite-backup -- -C lto=thin -C codegen-units=16
FROM builder-enterprise-migrate AS builder-enterprise-repack
RUN CARGO_BUILD_JOBS=4 timeout -k 15 240 cargo rustc --release -p allsource-core \
        --bin allsource-repack-archive --features enterprise,analytics,search-remote-embed,offsite-backup -- -C lto=thin -C codegen-units=16
FROM builder-enterprise-repack AS builder-enterprise-erase
RUN CARGO_BUILD_JOBS=4 timeout -k 15 240 cargo rustc --release -p allsource-core \
        --bin allsource-erase --features enterprise,analytics,search-remote-embed,offsite-backup -- -C lto=thin -C codegen-units=16
FROM builder-enterprise-erase AS builder-enterprise
RUN CARGO_BUILD_JOBS=4 timeout -k 15 240 cargo rustc --release -p allsource-core \
        --bin allsource-restore --features enterprise,analytics,search-remote-embed,offsite-backup -- -C lto=thin -C codegen-units=16 && \
    strip /app/target/release/allsource-core /app/target/release/allsource-migrate-storage /app/target/release/allsource-repack-archive /app/target/release/allsource-erase /app/target/release/allsource-restore

# =============================================================================
# Stage 4a: Runtime Community - Distroless (Apache 2.0, open source)
# =============================================================================
FROM gcr.io/distroless/static-debian12:nonroot AS runtime-community

ARG VERSION=dev
ARG REVISION=unknown
ARG BUILDTIME=unknown

LABEL org.opencontainers.image.title="AllSource Core (Community)" \
      org.opencontainers.image.description="High-performance event store built in Rust — community edition" \
      org.opencontainers.image.version="${VERSION}" \
      org.opencontainers.image.revision="${REVISION}" \
      org.opencontainers.image.created="${BUILDTIME}" \
      org.opencontainers.image.vendor="AllSource Team" \
      org.opencontainers.image.licenses="Apache-2.0" \
      org.opencontainers.image.source="https://github.com/all-source-os/allsource-monorepo" \
      org.opencontainers.image.base.name="gcr.io/distroless/static-debian12:nonroot"

WORKDIR /app
COPY --from=builder-community /app/target/release/allsource-core ./allsource-core
COPY --from=builder-community /app/target/release/allsource-migrate-storage ./allsource-migrate-storage
COPY --from=builder-community /app/target/release/allsource-repack-archive ./allsource-repack-archive
COPY --from=builder-community /app/target/release/allsource-erase ./allsource-erase
EXPOSE 3900

ENV RUST_LOG=allsource_core=info,tower_http=info \
    ALLSOURCE_HOST=0.0.0.0 \
    ALLSOURCE_PORT=3900 \
    ALLSOURCE_DATA_DIR=/app/data \
    PORT=3900

ENTRYPOINT ["./allsource-core"]

# =============================================================================
# Stage 4b: Runtime Enterprise (DEFAULT) - Distroless (BSL 1.1)
# =============================================================================
FROM gcr.io/distroless/static-debian12:nonroot AS runtime

ARG VERSION=dev
ARG REVISION=unknown
ARG BUILDTIME=unknown

LABEL org.opencontainers.image.title="AllSource Core (Enterprise)" \
      org.opencontainers.image.description="High-performance event store built in Rust — enterprise edition" \
      org.opencontainers.image.version="${VERSION}" \
      org.opencontainers.image.revision="${REVISION}" \
      org.opencontainers.image.created="${BUILDTIME}" \
      org.opencontainers.image.vendor="AllSource Team" \
      org.opencontainers.image.licenses="BSL-1.1" \
      org.opencontainers.image.source="https://github.com/all-source-os/allsource-monorepo" \
      org.opencontainers.image.base.name="gcr.io/distroless/static-debian12:nonroot"

WORKDIR /app
COPY --from=builder-enterprise /app/target/release/allsource-core ./allsource-core
COPY --from=builder-enterprise /app/target/release/allsource-migrate-storage ./allsource-migrate-storage
COPY --from=builder-enterprise /app/target/release/allsource-repack-archive ./allsource-repack-archive
COPY --from=builder-enterprise /app/target/release/allsource-erase ./allsource-erase
COPY --from=builder-enterprise /app/target/release/allsource-restore ./allsource-restore
EXPOSE 3900

ENV RUST_LOG=allsource_core=info,tower_http=info \
    ALLSOURCE_HOST=0.0.0.0 \
    ALLSOURCE_PORT=3900 \
    ALLSOURCE_DATA_DIR=/app/data \
    PORT=3900

ENTRYPOINT ["./allsource-core"]

# =============================================================================
# Stage 4c: Runtime Community Alpine - With Docker HEALTHCHECK
# =============================================================================
FROM alpine:${ALPINE_VERSION} AS runtime-community-alpine

ARG VERSION=dev
ARG REVISION=unknown
ARG BUILDTIME=unknown

LABEL org.opencontainers.image.title="AllSource Core (Community)" \
      org.opencontainers.image.description="High-performance event store built in Rust — community edition" \
      org.opencontainers.image.version="${VERSION}" \
      org.opencontainers.image.revision="${REVISION}" \
      org.opencontainers.image.created="${BUILDTIME}" \
      org.opencontainers.image.vendor="AllSource Team" \
      org.opencontainers.image.licenses="Apache-2.0" \
      org.opencontainers.image.source="https://github.com/all-source-os/allsource-monorepo" \
      org.opencontainers.image.base.name="alpine:${ALPINE_VERSION}"

RUN apk upgrade --no-cache && \
    apk add --no-cache curl ca-certificates && \
    addgroup -g 1000 -S allsource && \
    adduser -u 1000 -S allsource -G allsource -h /app -s /sbin/nologin && \
    mkdir -p /app/data && \
    chown -R allsource:allsource /app

WORKDIR /app
COPY --from=builder-community --chown=allsource:allsource /app/target/release/allsource-core ./allsource-core
COPY --from=builder-community --chown=allsource:allsource /app/target/release/allsource-migrate-storage ./allsource-migrate-storage
COPY --from=builder-community --chown=allsource:allsource /app/target/release/allsource-repack-archive ./allsource-repack-archive
COPY --from=builder-community --chown=allsource:allsource /app/target/release/allsource-erase ./allsource-erase
COPY --chown=allsource:allsource apps/core/docker-entrypoint.sh /app/docker-entrypoint.sh
RUN chmod +x /app/docker-entrypoint.sh
USER allsource
EXPOSE 3900

ENV RUST_LOG=allsource_core=info,tower_http=info \
    ALLSOURCE_HOST=0.0.0.0 \
    ALLSOURCE_PORT=3900 \
    ALLSOURCE_DATA_DIR=/app/data \
    PORT=3900

HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
    CMD curl -f http://localhost:3900/health || exit 1

# Wrapper script supports the optional ALLSOURCE_MIGRATE_FLAT_TO_TENANT
# one-shot migration. When unset, the script execs allsource-core directly.
ENTRYPOINT ["/app/docker-entrypoint.sh"]

# =============================================================================
# Stage 4d: Runtime Enterprise Alpine - With Docker HEALTHCHECK
# =============================================================================
FROM alpine:${ALPINE_VERSION} AS runtime-alpine

ARG VERSION=dev
ARG REVISION=unknown
ARG BUILDTIME=unknown

LABEL org.opencontainers.image.title="AllSource Core (Enterprise)" \
      org.opencontainers.image.description="High-performance event store built in Rust — enterprise edition" \
      org.opencontainers.image.version="${VERSION}" \
      org.opencontainers.image.revision="${REVISION}" \
      org.opencontainers.image.created="${BUILDTIME}" \
      org.opencontainers.image.vendor="AllSource Team" \
      org.opencontainers.image.licenses="BSL-1.1" \
      org.opencontainers.image.source="https://github.com/all-source-os/allsource-monorepo" \
      org.opencontainers.image.base.name="alpine:${ALPINE_VERSION}"

RUN apk upgrade --no-cache && \
    apk add --no-cache curl ca-certificates && \
    addgroup -g 1000 -S allsource && \
    adduser -u 1000 -S allsource -G allsource -h /app -s /sbin/nologin && \
    mkdir -p /app/data && \
    chown -R allsource:allsource /app

WORKDIR /app
COPY --from=builder-enterprise --chown=allsource:allsource /app/target/release/allsource-core ./allsource-core
COPY --from=builder-enterprise --chown=allsource:allsource /app/target/release/allsource-migrate-storage ./allsource-migrate-storage
COPY --from=builder-enterprise --chown=allsource:allsource /app/target/release/allsource-repack-archive ./allsource-repack-archive
COPY --from=builder-enterprise --chown=allsource:allsource /app/target/release/allsource-erase ./allsource-erase
COPY --from=builder-enterprise --chown=allsource:allsource /app/target/release/allsource-restore ./allsource-restore
COPY --chown=allsource:allsource apps/core/docker-entrypoint.sh /app/docker-entrypoint.sh
RUN chmod +x /app/docker-entrypoint.sh
USER allsource
EXPOSE 3900

ENV RUST_LOG=allsource_core=info,tower_http=info \
    ALLSOURCE_HOST=0.0.0.0 \
    ALLSOURCE_PORT=3900 \
    ALLSOURCE_DATA_DIR=/app/data \
    PORT=3900

HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
    CMD curl -f http://localhost:3900/health || exit 1

# Wrapper script supports the optional ALLSOURCE_MIGRATE_FLAT_TO_TENANT
# one-shot migration. When unset, the script execs allsource-core directly.
ENTRYPOINT ["/app/docker-entrypoint.sh"]
