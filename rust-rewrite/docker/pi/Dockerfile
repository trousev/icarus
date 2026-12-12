# pi in a container: one per conversation, no access to the host.
#
#   docker build -f docker/pi/Dockerfile --build-arg PI_VERSION=1.8.0 -t icarus-pi:1.8.0 .
#
# The version is substituted by ./script/pi-image from pi.version. The node user (uid 1000)
# already exists in the node image, so there is no need to create it. The working directory is /workspace:
# the service mounts the chat's empty folder there read-only.
FROM node:24-bookworm-slim

ARG PI_VERSION

RUN apt-get update \
 && apt-get install -y --no-install-recommends bash ca-certificates git ripgrep curl \
 && rm -rf /var/lib/apt/lists/* \
 && npm install -g --ignore-scripts --no-audit --no-fund \
      "@earendil-works/pi-coding-agent@${PI_VERSION}" \
 && npm cache clean --force

# The history extension lives in the image: the service passes its path with -e and does not mount it from the host.
# The chmod is explicit: in git the file may be 0600, and the node user reads it.
COPY extensions/icarus-history.ts /opt/icarus/extensions/icarus-history.ts
COPY extensions/icarus-bridge.ts /opt/icarus/extensions/icarus-bridge.ts
RUN chmod 0644 /opt/icarus/extensions/icarus-history.ts /opt/icarus/extensions/icarus-bridge.ts

USER node
WORKDIR /workspace
ENTRYPOINT ["pi"]
