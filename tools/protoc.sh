#!/bin/sh
set -eu
PROJECT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
if [ -x "$PROJECT/.local/toolchain/usr/bin/protoc" ]; then
    LD_LIBRARY_PATH="$PROJECT/.local/toolchain/usr/lib/x86_64-linux-gnu${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" exec "$PROJECT/.local/toolchain/usr/bin/protoc" "$@"
fi
exec protoc "$@"
