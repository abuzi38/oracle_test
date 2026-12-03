#!/bin/sh
# Install the Oracle software and prepare its Kaspa RPC. Never creates a wallet.
set -eu
PROJECT=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
PREFIX=""
PORTABLE=false
SOFTWARE_ONLY=false
while [ "$#" -gt 0 ]; do
  case "$1" in
    --prefix) [ "$#" -ge 2 ] || { echo 'Missing prefix' >&2; exit 2; }; PREFIX=$2; PORTABLE=true; shift 2 ;;
    --software-only) SOFTWARE_ONLY=true; shift ;;
    *) echo 'Usage: sh install.sh [--prefix /absolute/path] [--software-only]' >&2; exit 2 ;;
  esac
done
if [ "$PORTABLE" = false ]; then
  [ "$(/usr/bin/id -u)" = 0 ] || { echo 'System installation requires root. Run sudo sh install.sh, or choose an explicit --prefix for portable installation.' >&2; exit 1; }
else
  case "$PREFIX" in /*) ;; *) echo 'Absolute prefix required' >&2; exit 2 ;; esac
fi
cd "$PROJECT"
sh tools/verify-compiler.sh
BUILD_TARGET=${CARGO_TARGET_DIR:-"$PROJECT/target"}
case "$BUILD_TARGET" in /*) ;; *) BUILD_TARGET="$PROJECT/$BUILD_TARGET" ;; esac
if [ -x bin/oracle-node ]; then
  NODE_SOURCE=bin/oracle-node
else
  # Cargo checks the source/lock/toolchain even when a previous binary exists.
  cargo build --locked --release --bins
  NODE_SOURCE=$BUILD_TARGET/release/oracle-node
fi
SIGNER_SOURCE=bin/oracle-signer
[ -x "$SIGNER_SOURCE" ] || SIGNER_SOURCE=$BUILD_TARGET/release/oracle-signer
# Validate a complete release before changing configuration, accounts or code.
for SOURCE in "$NODE_SOURCE" "$SIGNER_SOURCE" bin/silverc; do
  [ -f "$SOURCE" ] && [ -x "$SOURCE" ] && [ ! -L "$SOURCE" ] || { echo 'Missing or unsafe release executable; build both node and signer before installation.' >&2; exit 1; }
done
# Prove architecture/linker compatibility and matching versions before replacing
# any executable or touching an existing operator's configuration.
NODE_VERSION=$("$NODE_SOURCE" --version) || { echo 'Node executable cannot run on this host; check architecture and required glibc before updating.' >&2; exit 1; }
SIGNER_VERSION=$("$SIGNER_SOURCE" --version) || { echo 'Signer executable cannot run on this host; existing installation retained.' >&2; exit 1; }
[ -n "$NODE_VERSION" ] && [ "$SIGNER_VERSION" = "oracle-signer $NODE_VERSION" ] || { echo 'Node and signer release versions differ; existing installation retained.' >&2; exit 1; }
if [ "$PORTABLE" = false ]; then
  exec sh "$PROJECT/tools/install-system.sh" "$PROJECT" "$NODE_SOURCE" "$SIGNER_SOURCE" "$SOFTWARE_ONLY"
fi
# Refuse an old protocol before staging or replacing any executable.
python3 "$PROJECT/tools/manage-signer.py" --check-update "$PREFIX/config.json"
printf '%s\n' 'Portable installation: explicit --prefix preserves current-protocol configuration and state.'
for DIRECTORY in "$PREFIX" "$PREFIX/bin" "$PREFIX/state"; do
  [ ! -L "$DIRECTORY" ] || { echo 'Symlink installation directory rejected' >&2; exit 1; }
  mkdir -p "$DIRECTORY"
done
chmod 700 "$PREFIX/state"
sh "$PROJECT/tools/stage-executables.sh" "$PREFIX/bin" "$NODE_SOURCE" "$SIGNER_SOURCE" bin/silverc
if [ ! -e "$PREFIX/config.json" ] && [ ! -L "$PREFIX/config.json" ]; then
  (umask 077; set -C; cat config.example.json > "$PREFIX/config.json")
fi
install -m 644 LICENSE "$PREFIX/LICENSE"
cp -R third_party "$PREFIX/"
mkdir -p "$PREFIX/packages"
cp -R packages/compiler-sources "$PREFIX/packages/"
mkdir -p "$PREFIX/docs"
cp docs/CONTRACT-SECURITY.md docs/LIMITS.md docs/UPGRADE.md "$PREFIX/docs/"
if [ "$SOFTWARE_ONLY" = false ]; then
  sh "$PROJECT/tools/setup-kaspa.sh" "$PREFIX" "$PREFIX/config.json"
fi
printf 'Installed %s\nReview %s\nRun observation: %s --config %s --observe\n' "$PREFIX/bin/oracle-node" "$PREFIX/config.json" "$PREFIX/bin/oracle-node" "$PREFIX/config.json"
if [ "$SOFTWARE_ONLY" = true ]; then
  printf '%s\n' 'Software-only installation: no RPC check, wallet creation or service start.'
else
  printf '%s\n' 'Kaspa RPC is ready. No wallet was created and the Oracle worker was not started.'
fi
