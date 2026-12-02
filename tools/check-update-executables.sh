#!/bin/sh
# Disposable regression: incomplete releases cannot partially replace binaries.
set -eu
PROJECT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
SUITE=$(mktemp -d /tmp/oracle-executable-update.XXXXXX)
trap 'rm -rf "$SUITE"' EXIT HUP INT TERM
mkdir "$SUITE/bin" "$SUITE/source"
for ITEM in oracle-node oracle-signer silverc; do
    printf 'old %s\n' "$ITEM" > "$SUITE/bin/$ITEM"
    printf '#!/bin/sh\nexit 0\n' > "$SUITE/source/$ITEM"
    chmod 755 "$SUITE/source/$ITEM"
done
cp -R "$SUITE/bin" "$SUITE/expected"
if sh "$PROJECT/tools/stage-executables.sh" "$SUITE/bin" "$SUITE/source/oracle-node" "$SUITE/source/missing-signer" "$SUITE/source/silverc" 2>/dev/null; then
    echo 'Incomplete release accepted' >&2; exit 1
fi
for ITEM in oracle-node oracle-signer silverc; do
    cmp "$SUITE/bin/$ITEM" "$SUITE/expected/$ITEM"
done
ln -s "$SUITE/source/oracle-signer" "$SUITE/source/signer-link"
if sh "$PROJECT/tools/stage-executables.sh" "$SUITE/bin" "$SUITE/source/oracle-node" "$SUITE/source/signer-link" "$SUITE/source/silverc" 2>/dev/null; then
    echo 'Symlink release executable accepted' >&2; exit 1
fi
for ITEM in oracle-node oracle-signer silverc; do
    cmp "$SUITE/bin/$ITEM" "$SUITE/expected/$ITEM"
done
sh "$PROJECT/tools/stage-executables.sh" "$SUITE/bin" "$SUITE/source/oracle-node" "$SUITE/source/oracle-signer" "$SUITE/source/silverc"
for ITEM in oracle-node oracle-signer silverc; do
    cmp "$SUITE/bin/$ITEM" "$SUITE/source/$ITEM"
    test "$(stat -c %a "$SUITE/bin/$ITEM")" = 755
done
test "$(find "$SUITE/bin" -mindepth 1 -maxdepth 1 | wc -l)" = 3
printf '%s\n' 'PASS complete executable staging, incomplete release preservation, symlink rejection and cleanup'
