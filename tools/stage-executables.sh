#!/bin/sh
# Stage the complete executable set before replacing any installed executable.
set -eu
[ "$#" -eq 4 ] || { echo 'Usage: stage-executables.sh destination node signer compiler' >&2; exit 2; }
DESTINATION=$1
shift
for SOURCE in "$@"; do
    [ -f "$SOURCE" ] && [ -x "$SOURCE" ] && [ ! -L "$SOURCE" ] || { echo 'Missing or unsafe release executable' >&2; exit 1; }
done
[ -d "$DESTINATION" ] && [ ! -L "$DESTINATION" ] || { echo 'Unsafe executable destination' >&2; exit 1; }
STAGING=$(mktemp -d "$DESTINATION/.release.XXXXXX")
trap 'rm -rf "$STAGING"' EXIT HUP INT TERM
install -m 755 "$1" "$STAGING/oracle-node"
install -m 755 "$2" "$STAGING/oracle-signer"
install -m 755 "$3" "$STAGING/silverc"
for ITEM in oracle-node oracle-signer silverc; do
    mv -f "$STAGING/$ITEM" "$DESTINATION/$ITEM"
done
