# pi в контейнере: по одному на разговор, без доступа к хосту.
#
#   docker build -f docker/pi/Dockerfile --build-arg PI_VERSION=1.8.0 -t icarus-pi:1.8.0 .
#
# Версию подставляет ./script/pi-image из pi.version. Пользователь node (uid 1000)
# уже есть в образе node, поэтому создавать его не нужно. Рабочий каталог — /workspace:
# сервис монтирует туда пустую папку чата только для чтения.
FROM node:24-bookworm-slim

ARG PI_VERSION

RUN apt-get update \
 && apt-get install -y --no-install-recommends bash ca-certificates git ripgrep curl \
 && rm -rf /var/lib/apt/lists/* \
 && npm install -g --ignore-scripts --no-audit --no-fund \
      "@earendil-works/pi-coding-agent@${PI_VERSION}" \
 && npm cache clean --force

# Расширение истории лежит в образе: сервис передаёт его путь через -e и не монтирует хост.
# chmod явный: в git файл может лежать 0600, а читает его пользователь node.
COPY extensions/icarus-history.ts /opt/icarus/extensions/icarus-history.ts
RUN chmod 0644 /opt/icarus/extensions/icarus-history.ts

USER node
WORKDIR /workspace
ENTRYPOINT ["pi"]
