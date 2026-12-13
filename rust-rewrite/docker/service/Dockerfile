# The service: the panel and the binary, plus the Docker client it uses to start pi.
#
#   docker build -f docker/service/Dockerfile --build-arg ICARUS_VERSION=0.1.0 -t icarus:0.1.0 .
#
# The context is the rust-rewrite root. The panel is built from crates/panel with Trunk and
# embedded into the binary; the image carries no Node. The service runs on the host's Docker
# daemon (mounted socket), so the runtime image needs the docker CLI.
FROM rust:1.97.1-bookworm AS build

# pglite-rs downloads its prebuilt engine during the build; linking it needs zlib.
# Trunk downloads wasm-bindgen and wasm-opt, so it needs curl, tar, unzip and xz.
# The TLS library behind the provider model lists (aws-lc-rs, through reqwest) builds its C code
# with cmake.
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates cmake curl tar unzip xz-utils zlib1g-dev \
 && rm -rf /var/lib/apt/lists/* \
 && rustup target add wasm32-unknown-unknown

# A prebuilt Trunk; the version is pinned and the archive is checked against its published SHA-256.
ARG TRUNK_VERSION=0.22.2
RUN curl -fsSL -o /tmp/trunk.tar.gz \
      "https://github.com/trunk-rs/trunk/releases/download/v${TRUNK_VERSION}/trunk-x86_64-unknown-linux-musl.tar.gz" \
 && curl -fsSL -o /tmp/trunk.sha256 \
      "https://github.com/trunk-rs/trunk/releases/download/v${TRUNK_VERSION}/trunk-x86_64-unknown-linux-musl.tar.gz.sha256" \
 && test "$(cat /tmp/trunk.sha256)" = "$(sha256sum /tmp/trunk.tar.gz | cut -d' ' -f1)" \
 && tar -xzf /tmp/trunk.tar.gz -C /usr/local/bin \
 && chmod +x /usr/local/bin/trunk \
 && rm -f /tmp/trunk.tar.gz /tmp/trunk.sha256

WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
RUN cd crates/panel && trunk build --release

ARG ICARUS_VERSION
ENV ICARUS_VERSION=$ICARUS_VERSION
RUN cargo build --release --locked --package icarus

FROM debian:bookworm-slim

ARG ICARUS_VERSION
LABEL org.opencontainers.image.title="icarus" \
      org.opencontainers.image.version="$ICARUS_VERSION"

RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates curl zlib1g \
 && rm -rf /var/lib/apt/lists/* \
 && mkdir -p /srv/icarus/data \
 && chown -R 1000:1000 /srv/icarus

# The service starts one container per conversation through this CLI.
COPY --from=docker:27-cli /usr/local/bin/docker /usr/local/bin/docker
COPY --from=build /src/target/release/icarus /usr/local/bin/icarus
COPY docker/service/entrypoint.sh /usr/local/bin/icarus-entrypoint
RUN chmod +x /usr/local/bin/icarus-entrypoint

ENV HOME=/srv/icarus/data
WORKDIR /srv/icarus
EXPOSE 8080
HEALTHCHECK --interval=10s --timeout=3s --start-period=10s --retries=5 \
  CMD curl -fsS http://127.0.0.1:8080/api/health || exit 1
# Root only until the entrypoint owns the data and seeds the config: it drops to ICARUS_UID.
ENTRYPOINT ["/usr/local/bin/icarus-entrypoint", "icarus"]
