#!/bin/sh
# Copies the sources to another host, tests and builds there and installs the
# plugin. Hosts and paths come from deploy.conf (see deploy.conf.example).
# Paths in deploy.conf are relative to the home directory there.
# OpenCPN must not be running there, except as the unit named in REMOTE_UNIT,
# which is stopped for the swap and started again.
set -eu
cd "$(dirname "$0")/.."
[ -f deploy.conf ] || { echo "no deploy.conf; copy deploy.conf.example" >&2; exit 1; }
. ./deploy.conf
: "${REMOTE_HOST:?}" "${REMOTE_DIR:?}" "${REMOTE_PLUGIN:?}"
stamp=$(date +%Y-%m-%d)

rsync -a --delete --exclude 'build*' --exclude dist --exclude core/target --exclude .git --exclude deploy.conf \
  ./ "$REMOTE_HOST:$REMOTE_DIR/"
ssh -o ServerAliveInterval=15 "$REMOTE_HOST" "
  set -eu
  export PATH=\$HOME/.cargo/bin:\$PATH
  cd \$HOME/$REMOTE_DIR
  (cd core && cargo test 2>&1 | grep -E '^test result|FAILED|^error' ; cargo test >/dev/null 2>&1)
  cmake -S . -B build >/dev/null
  cmake --build build > build/build.log 2>&1 || { tail -30 build/build.log; exit 1; }
  [ -z '${REMOTE_UNIT:-}' ] || systemctl --user stop '${REMOTE_UNIT:-}'
  # Backups are not overwritten: the first one of a day is the one to keep.
  mkdir -p \$HOME/$REMOTE_DIR.backups
  cp -pn \$HOME/$REMOTE_PLUGIN \$HOME/$REMOTE_DIR.backups/\$(basename $REMOTE_PLUGIN).before-$stamp 2>/dev/null || echo \"no plugin backup made (none installed, or one of today exists)\"
  for conf in ${REMOTE_CONFIGS:-}; do cp -pn \$HOME/\$conf \$HOME/\$conf.before-$stamp; done
  cmake --install build
  [ -z '${REMOTE_UNIT:-}' ] || systemctl --user start '${REMOTE_UNIT:-}'
"
