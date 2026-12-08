# syntax=docker/dockerfile:1.7

FROM rust:1-bookworm@sha256:e8e9a26557403bec5a37ba8b0c3f57ec0992f984ade7dee820071ab418a86b85 AS builder
WORKDIR /build

ARG CARGO_BUILD_JOBS=4
ENV CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS}

# Cache dependency compilation
COPY Cargo.toml Cargo.lock ./
COPY crates/omode-common/Cargo.toml crates/omode-common/Cargo.toml
COPY crates/omode-hub/Cargo.toml crates/omode-hub/Cargo.toml
COPY crates/omode-cli/Cargo.toml crates/omode-cli/Cargo.toml

RUN mkdir -p crates/omode-common/src crates/omode-hub/src crates/omode-hub/migrations crates/omode-cli/src && \
    echo "pub fn _stub() {}" > crates/omode-common/src/lib.rs && \
    echo "pub fn _stub() {}" > crates/omode-hub/src/lib.rs && \
    echo "fn main() {}" > crates/omode-hub/src/main.rs && \
    echo "pub fn _stub() {}" > crates/omode-cli/src/lib.rs && \
    echo "fn main() {}" > crates/omode-cli/src/main.rs && \
    cargo build --release --locked --bin omode-hub && \
    rm -rf crates/omode-common/src crates/omode-hub/src crates/omode-cli/src

# Build real omode-hub binary
COPY crates/omode-common/src crates/omode-common/src
COPY crates/omode-hub/migrations crates/omode-hub/migrations
COPY crates/omode-hub/src crates/omode-hub/src
COPY crates/omode-cli/src crates/omode-cli/src

RUN touch crates/omode-common/src/lib.rs crates/omode-hub/src/lib.rs crates/omode-hub/src/main.rs && \
    cargo build --release --locked --bin omode-hub

FROM debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e AS runtime
WORKDIR /app

RUN groupadd --gid 10001 --system omode && \
    useradd --uid 10001 --gid omode --system --no-create-home --shell /usr/sbin/nologin omode && \
    mkdir -p /data /app/policy /app/roles && \
    chown -R omode:omode /data

COPY --from=builder /build/target/release/omode-hub /usr/local/bin/omode-hub
COPY --chown=root:root policy /app/policy
COPY --chown=root:root roles /app/roles
RUN chmod -R a-w /app/policy /app/roles

ENV OMODE_HUB_HOST=0.0.0.0 \
    OMODE_HUB_PORT=47721 \
    OMODE_DATA_DIR=/data \
    OMODE_DB_PATH=/data/omode-hub.db \
    OMODE_POLICY_DIR=/app/policy \
    OMODE_ROLES_DIR=/app/roles \
    RUST_LOG=info

USER omode
EXPOSE 47721
VOLUME ["/data"]

HEALTHCHECK --interval=30s --timeout=3s --start-period=5s --retries=3 \
    CMD ["/usr/local/bin/omode-hub", "--healthcheck"]

ENTRYPOINT ["/usr/local/bin/omode-hub"]
