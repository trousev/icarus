#!/bin/sh
# Starts as root only to take ownership of the data volume and seed the config, then drops to
# ICARUS_UID. pi runs as the same user: the chat directories it writes must belong to it.
set -eu

uid="${ICARUS_UID:-1000}"
gid="${ICARUS_GID:-1000}"

if [ "$(id -u)" = 0 ]; then
  # A fresh volume inherits the image's 1000; a variable owner needs it re-owned once.
  if [ "$(stat -c %u /srv/icarus/data)" != "$uid" ]; then
    chown -R "$uid:$gid" /srv/icarus/data
  fi
  config="${ICARUS_CONFIG:-/etc/icarus/config.yaml}"
  mkdir -p "$(dirname "$config")"
  [ -f "$config" ] || printf 'panel:\n  userHeader: Remote-User\n' > "$config"
  # --keep-groups keeps the supplementary groups, so the docker group from group_add survives.
  exec setpriv --reuid "$uid" --regid "$gid" --keep-groups "$@"
fi

exec "$@"
