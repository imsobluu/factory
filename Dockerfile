# syntax=docker/dockerfile:1.7

ARG NODE_IMAGE=node:24-bookworm-slim
ARG RUST_IMAGE=rust:1.99-bookworm

FROM ${NODE_IMAGE} AS web-builder

WORKDIR /web
RUN corepack enable
COPY apps/web/package.json apps/web/pnpm-lock.yaml apps/web/pnpm-workspace.yaml ./
RUN --mount=type=cache,id=factory-pnpm-store,target=/root/.local/share/pnpm/store \
    pnpm install --frozen-lockfile
COPY apps/web ./
RUN pnpm run build

FROM ${RUST_IMAGE} AS builder

WORKDIR /app

COPY Cargo.toml Cargo.lock factory.toml ./
COPY config ./config
COPY --from=web-builder /web/dist ./apps/web/dist
COPY crates ./crates

RUN --mount=type=cache,id=factory-cargo-registry,target=/usr/local/cargo/registry \
    --mount=type=cache,id=factory-cargo-git,target=/usr/local/cargo/git \
    --mount=type=cache,id=factory-cargo-target,target=/app/target \
    cargo build --release --locked -p factory-cli \
    && cp /app/target/release/factory /usr/local/bin/factory \
    && strip /usr/local/bin/factory

FROM debian:bookworm-slim AS runtime

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl git tini \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 10001 factory \
    && useradd --uid 10001 --gid 10001 --home-dir /data --shell /usr/sbin/nologin factory \
    && mkdir -p /data/state /data/runs \
    && chown -R 10001:10001 /data

USER factory
WORKDIR /data

VOLUME ["/data"]
EXPOSE 8787

HEALTHCHECK --interval=30s --timeout=5s --start-period=5s --retries=3 \
    CMD ["curl", "-fsS", "http://127.0.0.1:8787/api/v1/health"]

ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/factory"]
CMD ["server", "--root", "/data", "--bind", "0.0.0.0:8787"]

# The ARM64 fleet coordinator uses the official quota command in an isolated
# profile. Keep it outside PATH so it cannot take over interactive sign-ins.
FROM runtime AS agy-client
RUN curl --fail --silent --show-error --retry 3 --max-time 150 \
        https://storage.googleapis.com/antigravity-public/antigravity-cli/1.5.29-4984632496750592/linux-arm/cli_linux_arm64.tar.gz \
        -o /tmp/agy.tar.gz \
    && echo "040fbdca9f8baac95744e03d5861229745861d694ef59c5c52d24b9fc430e31f99f3a355debac8692dde8a9f260e2a85842c9611d0df4dc52cf92149b3ec1b3b  /tmp/agy.tar.gz" | sha512sum -c - \
    && tar -xzf /tmp/agy.tar.gz -C /tmp antigravity \
    && AGY_CLI_DISABLE_AUTO_UPDATE=true /tmp/antigravity usage --help >/dev/null

FROM runtime AS fleet
ARG RELEASE_BUILD_ID
LABEL org.opencontainers.image.source="https://github.com/imsobluu/factory" \
      org.opencontainers.image.revision="${RELEASE_BUILD_ID}"
COPY --from=agy-client --chmod=0755 /tmp/antigravity /opt/factory-tools/agy
ENV FACTORY_ANTIGRAVITY_CLIENT_BIN=/opt/factory-tools/agy
COPY --from=release_assets / /opt/factory-release/
COPY --from=release_assets --chmod=0755 /factory-aarch64-unknown-linux-gnu /usr/local/bin/factory
CMD ["server", "--root", "/data", "--bind", "0.0.0.0:8787", "--release-dir", "/opt/factory-release"]

FROM runtime AS local
COPY --from=builder /usr/local/bin/factory /usr/local/bin/factory
