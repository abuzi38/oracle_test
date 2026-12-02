#!/bin/sh
# Verify release archives and a disposable install/reinstall; never open live state.
set -eu
PROJECT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
OUTPUT=${1:-"$PROJECT/.local/releases"}
case "$OUTPUT" in /*) ;; *) OUTPUT="$PWD/$OUTPUT" ;; esac
VERSION=$(sed -n 's/^version = "\([^"]*\)"/\1/p' "$PROJECT/Cargo.toml" | head -n 1)
(cd "$OUTPUT" && sha256sum -c SHA256SUMS)
STAGING=$(mktemp -d "${TMPDIR:-/tmp}/oracle-check.XXXXXX")
trap 'rm -rf "$STAGING"' EXIT HUP INT TERM
for KIND in source linux-x86_64; do
  NAME="oracle-node-$VERSION-$KIND"
  tar -tzf "$OUTPUT/$NAME.tar.gz" > "$STAGING/list"
  if grep -E '(^/|(^|/)\.\.(/|$)|(^|/)(target|\.local|wallet\.json|credentials\.json|config\.json)(/|$)|\.sqlite3|\.log$|\.pyc$)' "$STAGING/list"; then
    echo 'Unexpected release path' >&2; exit 1
  fi
  tar -xzf "$OUTPUT/$NAME.tar.gz" -C "$STAGING"
done
SOURCE="$STAGING/oracle-node-$VERSION-source"
BINARY="$STAGING/oracle-node-$VERSION-linux-x86_64"
for ITEM in Cargo.lock vendor/argent-runtime/Cargo.toml vendor/argent-artifact/Cargo.toml docs/CONTRACT-SECURITY.md tools/check-package.sh tests/install-layout.sh; do test -f "$SOURCE/$ITEM"; done
for ITEM in GRENZEN-UND-ABLAEUFE.md PRUEFERGEBNIS.md STAKE-INCREMENTS-DESIGN.md STAKE-INCREMENTS-CONTRACT-DESIGN.md STAKE-INCREMENTS-RUNTIME-DESIGN.md STAKE-INCREMENTS-ACCEPTANCE.md STORAGE-SCANNER-REVIEW.md WALLET-RECLAIM-REVIEW.md; do
  test -f "$SOURCE/$ITEM" && test -f "$BINARY/$ITEM"
  cmp "$SOURCE/$ITEM" "$BINARY/$ITEM"
done
for ROOT in "$SOURCE" "$BINARY"; do
  for PROFILE in stake-v5 fifty-v2; do
    test -f "$ROOT/contracts/$PROFILE/provenance.json"
    (cd "$ROOT/contracts/$PROFILE" && sha256sum -c SHA256SUMS)
  done
done
test -f "$SOURCE/config.observer.example.json"
test -f "$BINARY/config.observer.example.json"
for ITEM in tools/install-system.sh tools/stage-executables.sh tools/oracle-node2.service tools/oracle-node2-signer.service tools/manage-signer.py tools/setup-kaspa.sh docker/Dockerfile docker/compose.yaml docker/entrypoint.sh; do test -f "$BINARY/$ITEM"; done
for ITEM in src tests target .local; do test ! -e "$BINARY/$ITEM"; done
test "$("$BINARY/bin/oracle-node" --version)" = "$VERSION"
test -x "$BINARY/bin/oracle-signer"
test "$("$BINARY/bin/oracle-signer" --version)" = "oracle-signer $VERSION"
"$BINARY/bin/oracle-node" --contracts > "$STAGING/contracts.json"
cmp "$BINARY/contracts.json" "$STAGING/contracts.json"
"$BINARY/bin/oracle-node" --contract-source governance-stake > "$STAGING/stake.sil"
cmp "$BINARY/contracts/attested/stake-build/sil/Stake.sil" "$STAGING/stake.sil"
"$BINARY/bin/oracle-node" --contract-source stake-v5 > "$STAGING/stake-v5.sil"
cmp "$BINARY/contracts/stake-v5/build/sil/Stake.sil" "$STAGING/stake-v5.sil"
"$BINARY/bin/oracle-node" --contract-source fifty-v2-job-argent > "$STAGING/fifty-v2-job.ag"
cmp "$BINARY/contracts/fifty-v2/contracts/oracle_fifty.ag" "$STAGING/fifty-v2-job.ag"
sh "$BINARY/tools/verify-compiler.sh"
cat "$BINARY"/packages/compiler-sources/silverc-build-sources.tar.gz.part* > "$STAGING/silverc-build-sources.tar.gz"
(cd "$STAGING" && sha256sum -c "$BINARY/packages/compiler-sources/SHA256SUMS")
sh "$SOURCE/tests/install-layout.sh" "$BINARY"
printf 'Archives and install/reinstall verified: %s\n' "$VERSION"
