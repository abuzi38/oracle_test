#!/bin/sh
# Versioned source and Linux packages; explicit inputs keep runtime state private.
set -eu
PROJECT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
OUTPUT=${1:-"$PROJECT/.local/releases"}
case "$OUTPUT" in /*) ;; *) OUTPUT="$PWD/$OUTPUT" ;; esac
mkdir -p "$OUTPUT"
cd "$PROJECT"
sh tools/verify-compiler.sh
BUILD_TARGET=${CARGO_TARGET_DIR:-"$PROJECT/target"}
case "$BUILD_TARGET" in /*) ;; *) BUILD_TARGET="$PROJECT/$BUILD_TARGET" ;; esac
BUILD_RELEASE="$BUILD_TARGET/release"
test -x "$BUILD_RELEASE/oracle-node" && test -x "$BUILD_RELEASE/oracle-signer" || { echo 'Build the release executable first' >&2; exit 1; }
VERSION=$("$BUILD_RELEASE/oracle-node" --version)
MANIFEST_VERSION=$(sed -n 's/^version = "\([^"]*\)"/\1/p' Cargo.toml | head -n 1)
test "$VERSION" = "$MANIFEST_VERSION" || { echo 'Executable version differs from Cargo.toml' >&2; exit 1; }
test "$("$BUILD_RELEASE/oracle-signer" --version)" = "oracle-signer $VERSION" || { echo 'Signer executable version differs from Cargo.toml' >&2; exit 1; }
EPOCH=${SOURCE_DATE_EPOCH:-$(date +%s)}
case "$EPOCH" in ''|*[!0-9]*) echo 'SOURCE_DATE_EPOCH must be an integer' >&2; exit 1 ;; esac
STAGING=$(mktemp -d "${TMPDIR:-/tmp}/oracle-package.XXXXXX")
trap 'rm -rf "$STAGING"' EXIT HUP INT TERM
SOURCE_NAME="oracle-node-$VERSION-source"
BINARY_NAME="oracle-node-$VERSION-linux-x86_64"
mkdir -p "$STAGING/$SOURCE_NAME/bin" "$STAGING/$BINARY_NAME/bin" "$STAGING/$BINARY_NAME/tools"
REVIEW_DOCS='GRENZEN-UND-ABLAEUFE.md PRUEFERGEBNIS.md STAKE-INCREMENTS-DESIGN.md STAKE-INCREMENTS-CONTRACT-DESIGN.md STAKE-INCREMENTS-RUNTIME-DESIGN.md STAKE-INCREMENTS-ACCEPTANCE.md STORAGE-SCANNER-REVIEW.md WALLET-RECLAIM-REVIEW.md'
for ITEM in Cargo.toml Cargo.lock rust-toolchain.toml .cargo .gitattributes .gitignore .github README.md LICENSE CHANGELOG.md config.example.json config.observer.example.json install.sh src tests contracts docs docker tools vendor third_party packages; do
  cp -R "$ITEM" "$STAGING/$SOURCE_NAME/"
done
for ITEM in $REVIEW_DOCS; do
  cp "$ITEM" "$STAGING/$SOURCE_NAME/"
  cp "$ITEM" "$STAGING/$BINARY_NAME/"
done
cp bin/silverc "$STAGING/$SOURCE_NAME/bin/"
for ITEM in README.md LICENSE CHANGELOG.md config.example.json config.observer.example.json install.sh contracts docs docker third_party packages; do
  cp -R "$ITEM" "$STAGING/$BINARY_NAME/"
done
cp "$BUILD_RELEASE/oracle-node" "$BUILD_RELEASE/oracle-signer" bin/silverc "$STAGING/$BINARY_NAME/bin/"
cp tools/verify-compiler.sh tools/oracle-node2.service tools/oracle-node2-signer.service tools/manage-signer.py tools/setup-kaspa.sh tools/install-system.sh tools/stage-executables.sh "$STAGING/$BINARY_NAME/tools/"
rm -f "$STAGING/$BINARY_NAME/third_party/generate_inventory.py"
"$BUILD_RELEASE/oracle-node" --contracts > "$STAGING/$BINARY_NAME/contracts.json"
if find "$STAGING" -type f \( -name wallet.json -o -name credentials.json -o -name config.json -o -name '*.sqlite3*' -o -name '*.log' -o -name '*.pyc' \) | read -r UNEXPECTED; then
  echo 'Runtime state found in release inputs' >&2
  exit 1
fi
for NAME in "$SOURCE_NAME" "$BINARY_NAME"; do
  tar --sort=name --mtime="@$EPOCH" --owner=0 --group=0 --numeric-owner -czf "$OUTPUT/$NAME.tar.gz" -C "$STAGING" "$NAME"
done
(cd "$OUTPUT" && sha256sum "$SOURCE_NAME.tar.gz" "$BINARY_NAME.tar.gz" > SHA256SUMS)
printf 'Packaged Oracle Node %s in %s\n' "$VERSION" "$OUTPUT"
