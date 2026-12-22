# The web UI; only its static build reaches the image.
FROM node:26-trixie-slim AS ui
WORKDIR /ui
COPY ui/package.json ui/package-lock.json ./
RUN --mount=type=cache,target=/root/.npm npm ci
COPY ui/ ./
RUN npm run build

# Native glibc build on the runtime's Ubuntu release.
FROM ubuntu:26.04 AS rust
RUN apt-get update \
    && apt-get install -y --no-install-recommends build-essential ca-certificates curl \
    && rm -rf /var/lib/apt/lists/*
ENV RUSTUP_HOME=/usr/local/rustup CARGO_HOME=/usr/local/cargo PATH=/usr/local/cargo/bin:$PATH
WORKDIR /src
COPY rust-toolchain.toml ./
RUN curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \
        | sh -s -- -y --profile minimal --default-toolchain none \
    && rustup toolchain install \
    && cargo install cargo-chef --locked

FROM rust AS plan
COPY . .
RUN cargo chef prepare --recipe-path recipe.json

# Dependencies build in their own layer, reused until Cargo.lock, a manifest or a vendored
# crate changes. The recipe keeps the `[patch]` paths into vendor/ but not the crates there.
FROM rust AS build
# Set to 1 (`--build-arg TOKIO_CONSOLE=1`) for the developer diagnostics build: the `tokio-console`
# feature, which needs the `tokio_unstable` cfg. Release, nightly and edge builds leave it empty.
ARG TOKIO_CONSOLE=""
# The steps below test for a non-empty value, so `0` or `false` would build the diagnostics build.
RUN case "$TOKIO_CONSOLE" in ""|1) ;; *) echo "TOKIO_CONSOLE must be empty or 1, not '$TOKIO_CONSOLE'" >&2; exit 1 ;; esac
COPY --from=plan /src/recipe.json ./
COPY vendor/ vendor/
RUN if [ -n "$TOKIO_CONSOLE" ]; then export RUSTFLAGS="--cfg tokio_unstable"; fi \
    && cargo chef cook --release --locked -p infinidysk ${TOKIO_CONSOLE:+--features tokio-console} \
        --recipe-path recipe.json
COPY . .
COPY --from=ui /ui/dist ui/dist
# The release tag and full commit hash, so the server reports what it was built from.
ARG COMMIT=""
ARG VERSION=""
RUN if [ -n "$TOKIO_CONSOLE" ]; then export RUSTFLAGS="--cfg tokio_unstable"; fi \
    && INFINIDYSK_VERSION="$VERSION" INFINIDYSK_COMMIT="$COMMIT" cargo build --release --locked -p infinidysk \
        ${TOKIO_CONSOLE:+--features tokio-console} \
    && cp target/release/infinidysk /usr/local/bin/infinidysk

# Only the binary, for the release archives (`--target binary --output type=local,dest=<dir>`).
# The unrar-rs license file must ship with binary distributions (UnRAR restriction).
FROM scratch AS binary
COPY --from=build /usr/local/bin/infinidysk /infinidysk
COPY licenses/unrar-rs-LICENSE /usr/share/doc/infinidysk/unrar-rs-LICENSE

FROM ubuntu:26.04
# The app runs as a non-root user: FUSE mounts through fusermount3 with `user_allow_other`,
# so `allow_other` no longer needs root, and /config plus the default mount folder belong
# to that user (a mounted /config volume must be writable by uid 1000). The base image
# already ships a uid-1000 user, so remove it first or useradd fails with "UID not unique".
# `upgrade` installs the Ubuntu security updates published since the base image was built.
# A build reuses this layer from the cache, so the packages are as old as that layer. Move
# the date to make every later build install them again; the weekly image scan
# (.github/workflows/rust-image-scan.yml) says when that is needed.
# /usr/bin/pebble is the base image's own service manager. This image never runs it, and no
# package owns it, so `upgrade` cannot update it.
ARG PACKAGES_REFRESHED=2026-12-21
RUN apt-get update \
    && DEBIAN_FRONTEND=noninteractive apt-get upgrade -y \
    && apt-get install -y --no-install-recommends ca-certificates ffmpeg fuse3 postgresql-client \
    && rm -rf /var/lib/apt/lists/* /usr/bin/pebble \
    && { getent passwd 1000 >/dev/null 2>&1 && userdel --remove "$(getent passwd 1000 | cut -d: -f1)"; true; } \
    && useradd --uid 1000 --user-group --create-home --shell /usr/sbin/nologin infinidysk \
    && mkdir -p /config /mnt/infinidysk \
    && chown infinidysk:infinidysk /config /mnt/infinidysk \
    && printf 'user_allow_other\n' >> /etc/fuse.conf
COPY --from=build /usr/local/bin/infinidysk /usr/local/bin/infinidysk
# The unrar-rs license file must ship with binary distributions (UnRAR restriction).
COPY licenses/unrar-rs-LICENSE /usr/share/doc/infinidysk/unrar-rs-LICENSE
# Declared after the layers above so a new commit does not rebuild them.
ARG COMMIT=""
ARG VERSION=""
LABEL org.opencontainers.image.title="neodysk" \
      org.opencontainers.image.description="Usenet-backed virtual filesystem with a SABnzbd-compatible API, FUSE and WebDAV" \
      org.opencontainers.image.source="https://github.com/DemianosHB/neodysk" \
      org.opencontainers.image.url="https://github.com/DemianosHB/neodysk" \
      org.opencontainers.image.documentation="https://github.com/DemianosHB/neodysk/wiki" \
      org.opencontainers.image.licenses="MIT" \
      org.opencontainers.image.revision="$COMMIT" \
      org.opencontainers.image.version="$VERSION"
VOLUME /config
EXPOSE 3000 3443 1119 563
USER infinidysk
# Healthy once the database, the FUSE mount (when /dev/fuse is there) and the import worker
# answer. The start period covers a first start that imports a 1.x install; a normal start
# turns healthy within seconds.
HEALTHCHECK --interval=30s --timeout=10s --start-period=10m --start-interval=5s --retries=3 \
    CMD ["/usr/local/bin/infinidysk", "healthcheck"]
ENTRYPOINT ["/usr/local/bin/infinidysk"]
