# Keep the Rust tag on the toolchain pinned in rust-toolchain.toml.
FROM rust:1.100.0-slim AS chef

RUN apt-get update \
	&& apt-get install -y --no-install-recommends \
	build-essential \
	ca-certificates \
	libssl-dev \
	pkg-config \
	&& rm -rf /var/lib/apt/lists/*

RUN cargo install --locked --version 0.1.78 cargo-chef

WORKDIR /usr/src/cassie

FROM chef AS planner

COPY . .
RUN cargo chef prepare --recipe-path recipe.json

# Cargo hashes these settings into symbol names, so the profile applies only to
# a build that uses the same ones.
# Fat LTO of the instrumented server exhausts the memory of the hosted arm64 runner.
FROM chef AS release-settings

ENV CARGO_PROFILE_RELEASE_LTO=thin CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16

# Runs an instrumented server under crates/cassie-server/examples/train_pgo.rs
# and records the profile that `builder` compiles with.
FROM release-settings AS pgo-trainer

RUN rustup component add llvm-tools

COPY . .

RUN --mount=type=cache,target=/usr/local/cargo/registry \
	RUSTFLAGS="-Cprofile-generate=/pgo/raw" cargo build --release --locked --bin cassie --target-dir /pgo/target \
	&& cargo build --locked -p cassie --example train_pgo

RUN set -eu; \
	export CASSIE_ROOT_PASSWORD=pgo-training CASSIE_STORAGE_PATH=/pgo/data; \
	export CASSIE_EXECUTION_RESULT_CACHE_ENABLED=false CASSIE_QUERY_MEMORY_BUDGET_BYTES=268435456; \
	/pgo/target/release/cassie & server=$!; \
	CASSIE_PGO_TARGET="host=127.0.0.1 user=root password=pgo-training dbname=postgres" target/debug/examples/train_pgo; \
	kill -TERM "$server"; \
	wait "$server"; \
	"$(rustc --print sysroot)/lib/rustlib/$(rustc --print host-tuple)/bin/llvm-profdata" merge --sparse -o /pgo/cassie.profdata /pgo/raw

FROM release-settings AS builder

COPY --from=pgo-trainer /pgo/cassie.profdata /pgo/cassie.profdata

ENV RUSTFLAGS="-Cprofile-use=/pgo/cassie.profdata"

COPY --from=planner /usr/src/cassie/recipe.json recipe.json

RUN --mount=type=cache,target=/usr/local/cargo/registry \
	cargo chef cook --release --locked --recipe-path recipe.json

COPY . .

# cargo-chef primes the target dir with a placeholder binary for dependency caching.
# Remove that stub so the final image always contains a binary built from the real sources.
RUN --mount=type=cache,target=/usr/local/cargo/registry \
	rm -f target/release/cassie target/release/deps/cassie* \
	&& cargo build --release --locked --bin cassie \
	&& strip target/release/cassie || true

FROM node:24-bookworm-slim AS ui-builder

RUN npm install --global npm@12.2.1

RUN apt-get update \
	&& apt-get install -y --no-install-recommends ca-certificates \
	&& rm -rf /var/lib/apt/lists/*

WORKDIR /usr/src/cassie/ui

COPY ui/package.json ui/package-lock.json ./
RUN npm ci

COPY ui/ ./
RUN npm run build

FROM debian:trixie-slim AS runtime-fs

RUN mkdir -p /data/cassie \
	&& chown -R 65532:65532 /data

FROM gcr.io/distroless/cc-debian13 AS runtime

WORKDIR /app

ENV CASSIE_REST_LISTEN=0.0.0.0:8080 \
	CASSIE_PGWIRE_LISTEN=0.0.0.0:5432 \
	CASSIE_STORAGE_PATH=/data/cassie \
	CASSIE_ADMIN_UI_DIR=/app/ui/dist

COPY --from=runtime-fs --chown=65532:65532 /data /data
COPY --from=builder /usr/src/cassie/target/release/cassie /app/cassie
COPY --from=ui-builder /usr/src/cassie/ui/dist /app/ui/dist

USER 65532:65532

EXPOSE 8080 5432

VOLUME ["/data"]

ENTRYPOINT ["/app/cassie"]
