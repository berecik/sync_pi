#!/bin/sh
# Copies the sources to another host, tests and builds there and installs the
# plugin. Hosts and paths come from deploy.conf (see deploy.conf.example).
# OpenCPN must not be running there, except as the unit named in REMOTE_UNIT,
# which is stopped for the swap and started again.
set -eu
cd "$(dirname "$0")/.."
[ -f deploy.conf ] || { echo "no deploy.conf; copy deploy.conf.example" >&2; exit 1; }
. ./deploy.conf
: "${REMOTE_HOST:?}" "${REMOTE_DIR:?}" "${REMOTE_PLUGIN:?}"
stamp=$(date +%Y-%m-%d)

rsync -a --delete --exclude build --exclude core/target --exclude .git --exclude deploy.conf \
  ./ "$REMOTE_HOST:$REMOTE_DIR/"
ssh "$REMOTE_HOST" "
  set -eu
  export PATH=\$HOME/.cargo/bin:\$PATH
  cd $REMOTE_DIR
  (cd core && cargo test)
  cmake -S . -B build >/dev/null
  cmake --build build
  [ -z '${REMOTE_UNIT:-}' ] || systemctl --user stop '${REMOTE_UNIT:-}'
  [ ! -f $REMOTE_PLUGIN ] || cp -p $REMOTE_PLUGIN $REMOTE_PLUGIN.before-$stamp
  for conf in ${REMOTE_CONFIGS:-}; do [ ! -f \$conf ] || cp -p \$conf \$conf.before-$stamp; done
  cmake --install build
  [ -z '${REMOTE_UNIT:-}' ] || systemctl --user start '${REMOTE_UNIT:-}'
"
