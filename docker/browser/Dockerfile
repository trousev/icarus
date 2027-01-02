# Moli in a container: one browser per chat, driven over CDP by the service.
#
#   ./script/browser-image
#
# Moli is a standalone Rust browser engine (no Chromium). The service starts this image with
# --pid=container:<pi> so the browser dies with the chat's agent container.

FROM debian:bookworm-slim

ARG MOLI_VERSION=1.1.39
ARG TARGETARCH=amd64

RUN apt-get update \
 && apt-get install -y --no-install-recommends \
      ca-certificates curl libfontconfig1 libfreetype6 libpng16-16 libbrotli1 \
      libexpat1 libbz2-1.0 libstdc++6 libgcc-s1 zlib1g \
 && rm -rf /var/lib/apt/lists/*

RUN case "$TARGETARCH" in \
      amd64) ARCH=x86_64 ;; \
      arm64) ARCH=aarch64 ;; \
      *) echo "unsupported architecture: $TARGETARCH" >&2; exit 1 ;; \
    esac \
 && curl -fsSL \
      "https://github.com/lexmount/moli/releases/download/v${MOLI_VERSION}/moli-${ARCH}-unknown-linux-gnu.tar.gz" \
      -o /tmp/moli.tar.gz \
 && mkdir -p /opt/moli \
 && tar xzf /tmp/moli.tar.gz -C /opt/moli --strip-components=1 \
 && install -m 0755 /opt/moli/moli /usr/local/bin/moli \
 && rm -rf /opt/moli /tmp/moli.tar.gz \
 && useradd -u 65532 -r -s /usr/sbin/nologin moli

USER moli
ENTRYPOINT ["moli"]
