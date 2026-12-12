# pi in a container: one per conversation, no access to the host.
#
#   docker build -f docker/pi/Dockerfile --build-arg PI_VERSION=1.8.0 -t icarus-pi:0.1.0 .
#
# PI_VERSION comes from pi.version and is checked against the lockfile. PRODUCT_VERSION is
# the product release (./script/version) and is the image tag: the pi image rolls together
# with the service, never on its own.
FROM node:24-bookworm-slim

ARG PI_VERSION
ARG PRODUCT_VERSION=0.0.0

LABEL org.opencontainers.image.title="icarus-pi" \
      org.opencontainers.image.version="$PRODUCT_VERSION" \
      pro.trousev.icarus.pi.version="$PI_VERSION"

RUN apt-get update \
 && apt-get install -y --no-install-recommends bash ca-certificates git ripgrep curl \
 && rm -rf /var/lib/apt/lists/*

# The lockfile pins pi and every transitive dependency; --ignore-scripts keeps install scripts out.
WORKDIR /opt/pi
COPY docker/pi/package.json docker/pi/package-lock.json ./
RUN npm ci --ignore-scripts --omit=dev --no-audit --no-fund \
 && npm cache clean --force \
 && ln -s /opt/pi/node_modules/.bin/pi /usr/local/bin/pi \
 && test "$(node -p 'require("/opt/pi/node_modules/@earendil-works/pi-coding-agent/package.json").version')" = "$PI_VERSION"

# The history extension lives in the image: the service passes its path with -e and does not mount it from the host.
# The chmod is explicit: in git the file may be 0600, and the node user reads it.
COPY extensions/icarus-history.ts /opt/icarus/extensions/icarus-history.ts
RUN chmod 0644 /opt/icarus/extensions/icarus-history.ts

USER node
WORKDIR /workspace
ENTRYPOINT ["pi"]
