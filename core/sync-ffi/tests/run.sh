#!/bin/sh
# Builds the static library and runs the C test against it.
set -e
cd "$(dirname "$0")/../.."
cargo build -p sync-ffi --release 2>&1 | grep -E '^error|warning: unused' || true
if [ "$(uname)" = Darwin ]; then LIBS="-framework Security -framework CoreFoundation -framework SystemConfiguration"; else LIBS="-lpthread -ldl -lm"; fi
cc -Wall -Wextra -Isync-ffi/include sync-ffi/tests/ffi_test.c target/release/libsynccore.a $LIBS -o target/ffi_test
./target/ffi_test
