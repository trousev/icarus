# Moli in a container: one browser per chat, driven over CDP by the service.
#
#   ./script/browser-image
#
# MOLI_VERSION comes from docker/browser/VERSION; PRODUCT_VERSION is the product release
# (./script/version) and is the image tag: the browser image rolls together with the service,
# never on its own, exactly like the pi image.
#
# Moli is a standalone Rust browser engine (no Chromium). The service starts this image with
# --pid=container:<pi> so the browser dies with the chat's agent container.

FROM debian:bookworm-slim

ARG MOLI_VERSION=1.1.39
ARG PRODUCT_VERSION=0.0.0

LABEL org.opencontainers.image.title="icarus-moli" \
      org.opencontainers.image.version="$PRODUCT_VERSION" \
      pro.trousev.icarus.moli.version="$MOLI_VERSION"
ARG TARGETARCH=amd64
ARG MOLI_SHA256_AMD64=3a19585c06b78500e67596b8ed3b81641347e33a4a13286c149c2d300c8795b3
ARG MOLI_SHA256_ARM64=9ffcbc9ca4231b5d42af84deec0875626d57eb551432db663f1638a500757e20

RUN apt-get update \
 && apt-get install -y --no-install-recommends \
      ca-certificates curl libfontconfig1 libfreetype6 libpng16-16 libbrotli1 \
      libexpat1 libbz2-1.0 libstdc++6 libgcc-s1 zlib1g \
 && rm -rf /var/lib/apt/lists/*

RUN case "$TARGETARCH" in \
      amd64) ARCH=x86_64; SHA="$MOLI_SHA256_AMD64" ;; \
      arm64) ARCH=aarch64; SHA="$MOLI_SHA256_ARM64" ;; \
      *) echo "unsupported architecture: $TARGETARCH" >&2; exit 1 ;; \
    esac \
 && curl -fsSL \
      "https://github.com/lexmount/moli/releases/download/v${MOLI_VERSION}/moli-${ARCH}-unknown-linux-gnu.tar.gz" \
      -o /tmp/moli.tar.gz \
 && echo "${SHA}  /tmp/moli.tar.gz" | sha256sum -c - \
 && mkdir -p /opt/moli \
 && tar xzf /tmp/moli.tar.gz -C /opt/moli --strip-components=1 \
 && install -m 0755 /opt/moli/moli /usr/local/bin/moli \
 && rm -rf /opt/moli /tmp/moli.tar.gz \
 && useradd -u 65532 -r -s /usr/sbin/nologin moli

USER moli
ENTRYPOINT ["moli"]
