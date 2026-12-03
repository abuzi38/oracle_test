#!/bin/sh
# Disposable package/source installer checks. No RPC, real service or operator wallet.
set -eu
PROJECT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
PACKAGE=${1:?Pass the extracted executable package directory}
[ -x "$PACKAGE/bin/oracle-node" ] || { echo 'Executable package required; build and package the node first' >&2; exit 2; }
SUITE=$(mktemp -d /tmp/oracle-installer-suite.XXXXXX)
trap 'rm -rf "$SUITE"' EXIT HUP INT TERM
COUNT=0
passed() { COUNT=$((COUNT+1)); printf 'PASS %s\n' "$1"; }
fail() { printf '%s\n' "$1" >&2; exit 1; }
fixture_database() {
    python3 - "$1" <<'DB'
import sqlite3,sys
with sqlite3.connect(sys.argv[1]) as db:
    db.execute('CREATE TABLE IF NOT EXISTS fixture_marker(value TEXT)')
    db.execute("INSERT INTO fixture_marker VALUES('synthetic current journal')")
    db.execute('PRAGMA application_id=1330790708')
DB
}

mkdir -p "$SUITE/mock-bin"
cat > "$SUITE/mock-bin/systemctl" <<'MOCK'
#!/bin/sh
printf '%s\n' 'Unexpected portable systemctl call' >&2
exit 91
MOCK
chmod 755 "$SUITE/mock-bin/systemctl"
PORTABLE="$SUITE/portable install with spaces"
env PATH="$SUITE/mock-bin:/usr/bin:/bin" sh "$PACKAGE/install.sh" --prefix "$PORTABLE" --software-only > "$SUITE/fresh.out"
test -x "$PORTABLE/bin/oracle-node"
test -f "$PORTABLE/config.json"
test -d "$PORTABLE/state"
test "$(stat -c %a "$PORTABLE/state")" = 700
test ! -e "$PORTABLE/state/wallet.json"
test ! -e "$PORTABLE/state/attested-v4.sqlite3"
grep '"database": "state/attested-v4.sqlite3"' "$PORTABLE/config.json" >/dev/null
grep '"wallet": "state/wallet.json"' "$PORTABLE/config.json" >/dev/null
passed 'explicit prefix keeps portable layout and creates no wallet or database'
python3 - "$PORTABLE/config.json" <<'CFG'
import json,sys
from pathlib import Path
p=Path(sys.argv[1]);v=json.loads(p.read_text());v['poll_seconds']=7;p.write_text(json.dumps(v,indent=2)+'\n')
CFG
printf '%s\n' 'synthetic wallet sentinel' > "$PORTABLE/state/wallet.json"
fixture_database "$PORTABLE/state/attested-v4.sqlite3"
printf '%s\n' 'synthetic WAL sentinel' > "$PORTABLE/state/attested-v4.sqlite3-wal"
printf '%s\n' 'synthetic SHM sentinel' > "$PORTABLE/state/attested-v4.sqlite3-shm"
printf '%s\n' 'synthetic credentials sentinel' > "$PORTABLE/state/credentials.json"
printf '%s\n' 'synthetic lock sentinel' > "$PORTABLE/state/wallet.json.stake.lock"
mkdir "$SUITE/expected"
cp -R "$PORTABLE/state" "$SUITE/expected/"
cp "$PORTABLE/config.json" "$SUITE/expected/config.json"
env PATH="$SUITE/mock-bin:/usr/bin:/bin" sh "$PACKAGE/install.sh" --prefix "$PORTABLE" --software-only > "$SUITE/reinstall.out"
cmp "$SUITE/expected/config.json" "$PORTABLE/config.json"
for FILE in wallet.json attested-v4.sqlite3 attested-v4.sqlite3-wal attested-v4.sqlite3-shm credentials.json wallet.json.stake.lock; do
    cmp "$SUITE/expected/state/$FILE" "$PORTABLE/state/$FILE"
done
passed 'portable reinstall preserves exact config, wallet, journal, WAL, credentials and lock bytes'
# Rejected upgrades must leave the previous executable and all financial bytes intact.
printf '%s\n' 'old executable sentinel' > "$PORTABLE/bin/oracle-node"
cp "$PORTABLE/bin/oracle-node" "$SUITE/old-binary"
python3 - "$PORTABLE/config.json" <<'OLD'
import json,sys
from pathlib import Path
p=Path(sys.argv[1]);v=json.loads(p.read_text());v['registration']=None;p.write_text(json.dumps(v))
OLD
if env PATH="$SUITE/mock-bin:/usr/bin:/bin" sh "$PACKAGE/install.sh" --prefix "$PORTABLE" --software-only > "$SUITE/old-profile.out" 2>&1; then fail 'Old registration configuration was silently adopted'; fi
grep 'incompatible configuration or journal storage' "$SUITE/old-profile.out" >/dev/null
cmp "$PORTABLE/bin/oracle-node" "$SUITE/old-binary"
cmp "$PORTABLE/state/wallet.json" "$SUITE/expected/state/wallet.json"
cp "$SUITE/expected/config.json" "$PORTABLE/config.json"
python3 - "$PORTABLE/state/attested-v4.sqlite3" <<'OLDDB'
import sqlite3,sys
with sqlite3.connect(sys.argv[1]) as db: db.execute('PRAGMA application_id=0')
OLDDB
cp "$PORTABLE/state/attested-v4.sqlite3" "$SUITE/old-journal"
if env PATH="$SUITE/mock-bin:/usr/bin:/bin" sh "$PACKAGE/install.sh" --prefix "$PORTABLE" --software-only > "$SUITE/old-db.out" 2>&1; then fail 'Old nonempty database was adopted'; fi
cmp "$PORTABLE/bin/oracle-node" "$SUITE/old-binary"
cmp "$PORTABLE/state/attested-v4.sqlite3" "$SUITE/old-journal"
passed 'old configuration and nonempty journal abort before executable or wallet replacement'

for PART in prefix bin state; do
    ROOT="$SUITE/symlink-$PART"
    mkdir -p "$SUITE/link-target-$PART"
    case "$PART" in
        prefix) ln -s "$SUITE/link-target-$PART" "$ROOT" ;;
        *) mkdir "$ROOT"; ln -s "$SUITE/link-target-$PART" "$ROOT/$PART" ;;
    esac
    if env PATH="$SUITE/mock-bin:/usr/bin:/bin" sh "$PACKAGE/install.sh" --prefix "$ROOT" --software-only > "$SUITE/symlink.out" 2>&1; then fail "Symlink $PART was accepted"; fi
    test -z "$(find "$SUITE/link-target-$PART" -mindepth 1 -print -quit)"
done
passed 'portable prefix, binary and state symlinks are rejected before following them'
if [ "$(id -u)" -ne 0 ]; then
    if env PATH="$SUITE/mock-bin:/usr/bin:/bin" sh "$PACKAGE/install.sh" --software-only > "$SUITE/nonroot.out" 2>&1; then fail 'Default system install accepted a non-root caller'; fi
    grep -Ei 'root|sudo' "$SUITE/nonroot.out" >/dev/null
    passed 'non-root default installation fails with an explicit root/sudo instruction'
fi
if [ "$(id -u)" -eq 0 ]; then
    # Only paths under this private, guarded test root are mutable. Account and
    # service commands are fixtures; numeric ownership applies to scratch files.
    FIXTURE_PACKAGE="$SUITE/system-package"
    cp -a --reflink=auto "$PACKAGE" "$FIXTURE_PACKAGE"
    rm "$FIXTURE_PACKAGE/tools/setup-kaspa.sh"
    cat > "$FIXTURE_PACKAGE/tools/setup-kaspa.sh" <<'SETUP'
#!/bin/sh
printf 'kaspa-setup %s\n' "$*" >> "$INSTALL_FIXTURE/commands"
SETUP
    MOCK="$SUITE/system-mocks"
    mkdir "$MOCK"
    cat > "$MOCK/getent" <<'GETENT'
#!/bin/sh
case "$1:$2" in
 group:oracle-signer2)
  [ -f "$INSTALL_FIXTURE/signer-group" ] || exit 2
  echo 'oracle-signer2:x:998:' ;;
 passwd:oracle-signer2)
  [ -f "$INSTALL_FIXTURE/signer-user" ] || exit 2
  printf 'oracle-signer2:x:998:998::%s/var/lib/oracle-node2-signer:/usr/sbin/nologin\n' "$INSTALL_FIXTURE" ;;
 group:oracle-node2)
  [ -f "$INSTALL_FIXTURE/group" ] || exit 2
  echo 'oracle-node2:x:999:' ;;
 passwd:oracle-node2)
  [ -f "$INSTALL_FIXTURE/user" ] || exit 2
  if [ -f "$INSTALL_FIXTURE/foreign-home" ]; then HOME_PATH=/foreign-home; else HOME_PATH="$INSTALL_FIXTURE/var/lib/oracle-node2"; fi
  printf 'oracle-node2:x:999:999::%s:/usr/sbin/nologin\n' "$HOME_PATH" ;;
 *) exit 2 ;;
esac
GETENT
    cat > "$MOCK/groupadd" <<'GROUP'
#!/bin/sh
printf 'groupadd %s\n' "$*" >> "$INSTALL_FIXTURE/commands"
case "$*" in *oracle-signer2*) touch "$INSTALL_FIXTURE/signer-group" ;; *) touch "$INSTALL_FIXTURE/group" ;; esac
GROUP
    cat > "$MOCK/useradd" <<'USER'
#!/bin/sh
printf 'useradd %s\n' "$*" >> "$INSTALL_FIXTURE/commands"
case "$*" in *oracle-signer2*) touch "$INSTALL_FIXTURE/signer-user" ;; *) touch "$INSTALL_FIXTURE/user" ;; esac
USER
    cat > "$MOCK/chown" <<'CHOWN'
#!/usr/bin/python3
import os,sys
args=[v.replace('oracle-node2:oracle-node2','999:999').replace('root:oracle-node2','0:999') for v in sys.argv[1:]]
os.execv('/usr/bin/chown',['chown',*args])
CHOWN
    cat > "$MOCK/systemctl" <<'SYSTEMCTL'
#!/bin/sh
printf 'systemctl %s\n' "$*" >> "$INSTALL_FIXTURE/commands"
case "$1" in
 daemon-reload) exit 0 ;;
 show) exit 0 ;;
 *) echo 'Unexpected service action during installer fixture' >&2; exit 93 ;;
esac
SYSTEMCTL
    chmod 755 "$MOCK/"* "$FIXTURE_PACKAGE/tools/setup-kaspa.sh"
    ROOTS="$SUITE/system-roots"
    : > "$ROOTS"
    cleanup() {
        while IFS= read -r PRIVATE; do rm -rf "$PRIVATE"; done < "$ROOTS"
        rm -rf "$SUITE"
    }
    trap cleanup EXIT HUP INT TERM
    new_system_case() {
        INSTALL_FIXTURE=$(mktemp -d /tmp/oracle-system-install-test.XXXXXX)
        printf '%s\n' "$INSTALL_FIXTURE" >> "$ROOTS"
        chmod 700 "$INSTALL_FIXTURE"
        : > "$INSTALL_FIXTURE/commands"
        export INSTALL_FIXTURE
    }
    system_install() {
        env PATH="$MOCK:/usr/sbin:/usr/bin:/sbin:/bin" ORACLE_INSTALL_TEST_MODE=1 ORACLE_INSTALL_TEST_ROOT="$INSTALL_FIXTURE" \
            sh "$FIXTURE_PACKAGE/install.sh" "$@" > "$INSTALL_FIXTURE/output" 2>&1
    }
    new_system_case
    system_install --software-only || { cat "$INSTALL_FIXTURE/output" >&2; fail 'Fresh system fixture failed'; }
    STATE="$INSTALL_FIXTURE/var/lib/oracle-node2"
    CONFIG="$INSTALL_FIXTURE/etc/oracle-node2/config.json"
    test -x "$INSTALL_FIXTURE/opt/oracle-node2/bin/oracle-node"
    test -f "$CONFIG"
    test "$(stat -c %a "$STATE")" = 700
    test "$(stat -c %u "$STATE")" = 999
    test "$(stat -c %u:%g:%a "$CONFIG")" = 0:999:640
    test ! -e "$STATE/wallet.json"
    test ! -e "$STATE/attested-v4.sqlite3"
    test -x "$INSTALL_FIXTURE/opt/oracle-node2/bin/oracle-signer"
    test -x "$INSTALL_FIXTURE/opt/oracle-node2/libexec/oracle-wallet-provision"
    test "$(stat -c %u:%g:%a "$INSTALL_FIXTURE/var/lib/oracle-node2-signer")" = 998:998:700
    test "$(stat -c %u:%g:%a "$INSTALL_FIXTURE/var/lib/oracle-node2-credentials")" = 0:0:700
    test ! -e "$INSTALL_FIXTURE/var/lib/oracle-node2-credentials/oracle-wallet.credential"
    test "$(stat -c %u:%g:%a "$INSTALL_FIXTURE/etc/oracle-node2/signer.json")" = 0:998:640
    test ! -e "$INSTALL_FIXTURE/etc/systemd/system/oracle-node2.service"
    if grep -E '^systemctl |^kaspa-setup ' "$INSTALL_FIXTURE/commands"; then fail 'Software-only installer touched services or RPC'; fi
    python3 - "$CONFIG" "$INSTALL_FIXTURE" <<'JSON'
import json,sys
from pathlib import Path
cfg=json.loads(Path(sys.argv[1]).read_text());root=Path(sys.argv[2])
assert cfg['database']==str(root/'var/lib/oracle-node2/attested-v4.sqlite3')
assert 'registration' not in cfg
assert cfg['wallet']==str(root/'var/lib/oracle-node2/wallet.json')
assert cfg['compiler']==str(root/'opt/oracle-node2/bin/silverc')
JSON
    passed 'default system layout separates root-owned code/config, Oracle state, signer state and root credentials without creating a wallet or starting services'
    printf '%s\n' 'synthetic system wallet' > "$STATE/wallet.json"
    fixture_database "$STATE/attested-v4.sqlite3"
    printf '%s\n' 'synthetic system WAL' > "$STATE/attested-v4.sqlite3-wal"
    printf '%s\n' 'synthetic system credentials' > "$STATE/credentials.json"
    printf '%s\n' 'synthetic system lock' > "$STATE/wallet.json.stake.lock"
    chown 999:999 "$STATE/"*
    chmod 600 "$STATE/"*
    cp "$CONFIG" "$INSTALL_FIXTURE/expected-config"
    cp -R "$STATE" "$INSTALL_FIXTURE/expected-state"
    : > "$INSTALL_FIXTURE/commands"
    system_install --software-only || { cat "$INSTALL_FIXTURE/output" >&2; fail 'System reinstall failed'; }
    cmp "$CONFIG" "$INSTALL_FIXTURE/expected-config"
    for FILE in wallet.json attested-v4.sqlite3 attested-v4.sqlite3-wal credentials.json wallet.json.stake.lock; do cmp "$STATE/$FILE" "$INSTALL_FIXTURE/expected-state/$FILE"; done
    test ! -s "$INSTALL_FIXTURE/commands"
    passed 'system software-only reinstall preserves operator state without account, RPC or service actions'
    # Raising only the worker fee budget must fail before either executable is
    # replaced; the independent root signer policy requires explicit review.
    POLICY="$INSTALL_FIXTURE/etc/oracle-node2/signer.json"
    NODE="$INSTALL_FIXTURE/opt/oracle-node2/bin/oracle-node"
    SIGNER="$INSTALL_FIXTURE/opt/oracle-node2/bin/oracle-signer"
    cp "$NODE" "$INSTALL_FIXTURE/fee-original-node"
    cp "$SIGNER" "$INSTALL_FIXTURE/fee-original-signer"
    cp "$POLICY" "$INSTALL_FIXTURE/fee-original-policy"
    SIGNER_DB="$INSTALL_FIXTURE/var/lib/oracle-node2-signer/signer-attested-v4.sqlite3"
    CREDENTIAL="$INSTALL_FIXTURE/var/lib/oracle-node2-credentials/oracle-wallet.credential"
    python3 - "$SIGNER_DB" <<'SIGNERDB'
import sqlite3,sys
with sqlite3.connect(sys.argv[1]) as db:
    db.execute('CREATE TABLE synthetic_signed_intents(value TEXT)')
    db.execute("INSERT INTO synthetic_signed_intents VALUES('retain exact intent')")
    db.execute('PRAGMA application_id=1330860340')
SIGNERDB
    chown 998:998 "$SIGNER_DB"
    chmod 600 "$SIGNER_DB"
    printf '%s\n' 'synthetic encrypted credential sentinel' > "$CREDENTIAL"
    chmod 600 "$CREDENTIAL"
    cp "$SIGNER_DB" "$INSTALL_FIXTURE/fee-expected-signer-journal"
    cp "$CREDENTIAL" "$INSTALL_FIXTURE/fee-expected-credential"
    printf '%s\n' 'existing node survives fee policy mismatch' > "$NODE"
    printf '%s\n' 'existing signer survives fee policy mismatch' > "$SIGNER"
    cp "$NODE" "$INSTALL_FIXTURE/fee-node-sentinel"
    cp "$SIGNER" "$INSTALL_FIXTURE/fee-signer-sentinel"
    python3 - "$CONFIG" "$POLICY" <<'FEES'
import json,sys
from pathlib import Path
for name,fee in [(sys.argv[1],50000000),(sys.argv[2],25000000)]:
    p=Path(name);v=json.loads(p.read_text());v['max_fee_sompi']=fee;p.write_text(json.dumps(v,indent=2)+'\n')
FEES
    cp "$CONFIG" "$INSTALL_FIXTURE/fee-mismatch-config"
    cp "$POLICY" "$INSTALL_FIXTURE/fee-mismatch-policy"
    : > "$INSTALL_FIXTURE/commands"
    if system_install --software-only; then fail 'Worker fee increase silently replaced the signer policy'; fi
    grep 'Existing signer policy differs' "$INSTALL_FIXTURE/output" >/dev/null
    cmp "$NODE" "$INSTALL_FIXTURE/fee-node-sentinel"
    cmp "$SIGNER" "$INSTALL_FIXTURE/fee-signer-sentinel"
    cmp "$CONFIG" "$INSTALL_FIXTURE/fee-mismatch-config"
    cmp "$POLICY" "$INSTALL_FIXTURE/fee-mismatch-policy"
    cmp "$SIGNER_DB" "$INSTALL_FIXTURE/fee-expected-signer-journal"
    cmp "$CREDENTIAL" "$INSTALL_FIXTURE/fee-expected-credential"
    for FILE in wallet.json attested-v4.sqlite3 attested-v4.sqlite3-wal credentials.json wallet.json.stake.lock; do cmp "$STATE/$FILE" "$INSTALL_FIXTURE/expected-state/$FILE"; done
    test ! -s "$INSTALL_FIXTURE/commands"
    cp "$INSTALL_FIXTURE/fee-original-node" "$NODE"
    cp "$INSTALL_FIXTURE/fee-original-signer" "$SIGNER"
    cp "$INSTALL_FIXTURE/fee-original-policy" "$POLICY"
    cp "$INSTALL_FIXTURE/expected-config" "$CONFIG"
    rm "$SIGNER_DB" "$CREDENTIAL"
    passed 'worker 50m/signer 25m mismatch preserves both binaries, policy, wallet and journals before staging'
    cp "$NODE" "$INSTALL_FIXTURE/v4-node-sentinel"
    cp "$SIGNER" "$INSTALL_FIXTURE/v4-signer-sentinel"
    python3 - "$CONFIG" <<'UNSUPPORTEDSTAKE'
import json,sys
from pathlib import Path
p=Path(sys.argv[1]);v=json.loads(p.read_text());v['governance_registration']={'protocol':4};p.write_text(json.dumps(v))
UNSUPPORTEDSTAKE
    cp "$CONFIG" "$INSTALL_FIXTURE/unsupported-stake-config"
    : > "$INSTALL_FIXTURE/commands"
    if system_install --software-only; then fail 'Unsupported active stake profile was adopted'; fi
    grep 'only V5 stake is supported' "$INSTALL_FIXTURE/output" >/dev/null
    cmp "$NODE" "$INSTALL_FIXTURE/v4-node-sentinel"
    cmp "$SIGNER" "$INSTALL_FIXTURE/v4-signer-sentinel"
    cmp "$CONFIG" "$INSTALL_FIXTURE/unsupported-stake-config"
    for FILE in wallet.json attested-v4.sqlite3 attested-v4.sqlite3-wal credentials.json wallet.json.stake.lock; do cmp "$STATE/$FILE" "$INSTALL_FIXTURE/expected-state/$FILE"; done
    test ! -s "$INSTALL_FIXTURE/commands"
    cp "$INSTALL_FIXTURE/expected-config" "$CONFIG"
    passed 'unsupported active stake profile rejected before binary staging while historical V5 journals and wallet remain unchanged'
    cp "$INSTALL_FIXTURE/opt/oracle-node2/bin/oracle-node" "$INSTALL_FIXTURE/original-node"
    printf '%s\n' 'existing executable must survive rejected upgrade' > "$INSTALL_FIXTURE/opt/oracle-node2/bin/oracle-node"
    cp "$INSTALL_FIXTURE/opt/oracle-node2/bin/oracle-node" "$INSTALL_FIXTURE/node-sentinel"
    python3 - "$CONFIG" <<'OLDCFG'
import json,sys
from pathlib import Path
p=Path(sys.argv[1]);v=json.loads(p.read_text());v['registration']=None;p.write_text(json.dumps(v))
OLDCFG
    if system_install --software-only; then fail 'Managed old configuration was silently adopted'; fi
    grep 'incompatible configuration or journal storage' "$INSTALL_FIXTURE/output" >/dev/null
    cmp "$INSTALL_FIXTURE/opt/oracle-node2/bin/oracle-node" "$INSTALL_FIXTURE/node-sentinel"
    cp "$INSTALL_FIXTURE/expected-config" "$CONFIG"
    mv "$CONFIG" "$INSTALL_FIXTURE/missing-config"
    if system_install --software-only; then fail 'Missing configuration with retained wallet was adopted'; fi
    cmp "$INSTALL_FIXTURE/opt/oracle-node2/bin/oracle-node" "$INSTALL_FIXTURE/node-sentinel"
    mv "$INSTALL_FIXTURE/missing-config" "$CONFIG"
    python3 - "$INSTALL_FIXTURE/var/lib/oracle-node2-signer/signer-attested-v4.sqlite3" <<'OLDSIGNER'
import sqlite3,sys
with sqlite3.connect(sys.argv[1]) as db: db.execute('CREATE TABLE old_signed_responses(value TEXT)')
OLDSIGNER
    if system_install --software-only; then fail 'Managed old signer journal was adopted'; fi
    cmp "$INSTALL_FIXTURE/opt/oracle-node2/bin/oracle-node" "$INSTALL_FIXTURE/node-sentinel"
    rm "$INSTALL_FIXTURE/var/lib/oracle-node2-signer/signer-attested-v4.sqlite3"
    cmp "$STATE/wallet.json" "$INSTALL_FIXTURE/expected-state/wallet.json"
    cp "$INSTALL_FIXTURE/original-node" "$INSTALL_FIXTURE/opt/oracle-node2/bin/oracle-node"
    passed 'managed old config, missing config with retained wallet and old signer journal abort before executable replacement'

    system_install || { cat "$INSTALL_FIXTURE/output" >&2; fail 'System service setup failed'; }
    UNIT="$INSTALL_FIXTURE/etc/systemd/system/oracle-node2.service"
    test -f "$UNIT"
    grep 'User=oracle-node2' "$UNIT" >/dev/null
    grep 'ReadOnlyPaths=.*wallet.json' "$UNIT" >/dev/null
    grep 'LoadCredentialEncrypted=oracle-wallet:' "$INSTALL_FIXTURE/etc/systemd/system/oracle-node2-signer.service" >/dev/null
    grep 'InaccessiblePaths=.*oracle-node2-signer.*oracle-node2-credentials' "$UNIT" >/dev/null
    grep '^systemctl daemon-reload' "$INSTALL_FIXTURE/commands" >/dev/null
    grep '^kaspa-setup ' "$INSTALL_FIXTURE/commands" >/dev/null
    if grep -E '^systemctl .*\b(start|enable|restart)\b' "$INSTALL_FIXTURE/commands"; then fail 'Oracle service was enabled or started'; fi
    cmp "$CONFIG" "$INSTALL_FIXTURE/expected-config"
    cp "$UNIT" "$INSTALL_FIXTURE/expected-unit"
    : > "$INSTALL_FIXTURE/commands"
    system_install --software-only
    cmp "$UNIT" "$INSTALL_FIXTURE/expected-unit"
    test ! -s "$INSTALL_FIXTURE/commands"
    passed 'normal system setup installs a disabled Oracle unit while later code-only updates preserve it'
    grep '^Wants=network-online.target oracle-node2-signer.service$' "$UNIT" >/dev/null
    if grep '^Requires=.*oracle-node2-signer' "$UNIT"; then fail 'Signer failure still stops the scanner'; fi
    sed '/^After=/a Requires=oracle-node2-signer.service' "$UNIT" | sed 's/^Wants=network-online.target oracle-node2-signer.service$/Wants=network-online.target/' > "$INSTALL_FIXTURE/previous-coupled-unit"
    cp "$INSTALL_FIXTURE/previous-coupled-unit" "$UNIT"
    : > "$INSTALL_FIXTURE/commands"
    system_install || { cat "$INSTALL_FIXTURE/output" >&2; fail 'Previous signer-coupled unit upgrade failed'; }
    cmp "$UNIT" "$INSTALL_FIXTURE/expected-unit"
    if grep -E '^systemctl .*\b(start|enable|restart)\b' "$INSTALL_FIXTURE/commands"; then fail 'Unit upgrade started services'; fi
    passed 'exact previous signer-coupled worker unit upgrades without starting services; scanner no longer requires signer lifetime'
    printf '\n# operator-specific service\n' >> "$UNIT"
    cp "$UNIT" "$INSTALL_FIXTURE/foreign-unit"
    : > "$INSTALL_FIXTURE/commands"
    system_install --software-only
    cmp "$UNIT" "$INSTALL_FIXTURE/foreign-unit"
    if system_install; then fail 'Changed operator service was overwritten'; fi
    cmp "$UNIT" "$INSTALL_FIXTURE/foreign-unit"
    test ! -s "$INSTALL_FIXTURE/commands"
    passed 'code-only update retains a custom unit and normal setup refuses to replace it'
    chmod 700 "$INSTALL_FIXTURE/etc/oracle-node2"
    if system_install --software-only; then fail 'Unreadable configuration directory was accepted'; fi
    test "$(stat -c %a "$INSTALL_FIXTURE/etc/oracle-node2")" = 700
    cmp "$CONFIG" "$INSTALL_FIXTURE/expected-config"
    passed 'unsafe configuration directory permissions fail without repairing operator data'

    new_system_case
    touch "$INSTALL_FIXTURE/group" "$INSTALL_FIXTURE/user" "$INSTALL_FIXTURE/foreign-home"
    if system_install --software-only; then fail 'Unrelated same-name service account accepted'; fi
    test ! -e "$INSTALL_FIXTURE/var/lib/oracle-node2"
    passed 'existing unrelated service-account home is rejected'
    new_system_case
    mkdir -p "$INSTALL_FIXTURE/var/lib" "$INSTALL_FIXTURE/other-state"
    ln -s "$INSTALL_FIXTURE/other-state" "$INSTALL_FIXTURE/var/lib/oracle-node2"
    if system_install --software-only; then fail 'Symlink system state accepted'; fi
    test -z "$(find "$INSTALL_FIXTURE/other-state" -mindepth 1 -print -quit)"
    passed 'system state symlinks are rejected without touching their target'
    new_system_case
    mkdir -p "$INSTALL_FIXTURE/opt/oracle-node2/state"
    printf '%s\n' 'legacy wallet sentinel' > "$INSTALL_FIXTURE/opt/oracle-node2/state/wallet.json"
    if system_install --software-only; then fail 'Legacy in-prefix wallet was silently replaced by a system layout'; fi
    test ! -e "$INSTALL_FIXTURE/etc/oracle-node2/config.json"
    grep 'legacy wallet sentinel' "$INSTALL_FIXTURE/opt/oracle-node2/state/wallet.json" >/dev/null
    test ! -s "$INSTALL_FIXTURE/commands"
    passed 'legacy wallet prevents silently creating a second system configuration'
    new_system_case
    mkdir -p "$INSTALL_FIXTURE/var/lib" "$INSTALL_FIXTURE/other-signer"
    ln -s "$INSTALL_FIXTURE/other-signer" "$INSTALL_FIXTURE/var/lib/oracle-node2-signer"
    if system_install --software-only; then fail 'Symlink signer state accepted'; fi
    test -z "$(find "$INSTALL_FIXTURE/other-signer" -mindepth 1 -print -quit)"
    passed 'private signer storage cannot redirect provisioning into another directory'
    if command -v runuser >/dev/null 2>&1 && getent passwd nobody >/dev/null 2>&1; then
        chmod 755 "$SUITE" "$FIXTURE_PACKAGE"
        if runuser -u nobody -- sh "$FIXTURE_PACKAGE/install.sh" --software-only > "$SUITE/nonroot-system.out" 2>&1; then fail 'Default system mode accepted a non-root operator'; fi
        grep -Ei 'root|sudo' "$SUITE/nonroot-system.out" >/dev/null
        chmod 700 "$SUITE" "$FIXTURE_PACKAGE"
        passed 'default installation rejects non-root callers before any system action'
    fi

    # Exercise the managed source-install branch with real release executables
    # outside the source tree. Cargo is a fixture; account/service isolation stays on.
    new_system_case
    SOURCE_FIXTURE="$SUITE/source-package"
    EXTERNAL_TARGET="$SUITE/external cargo target"
    cp -a --reflink=auto "$FIXTURE_PACKAGE" "$SOURCE_FIXTURE"
    mkdir -p "$EXTERNAL_TARGET/release"
    mv "$SOURCE_FIXTURE/bin/oracle-node" "$EXTERNAL_TARGET/release/oracle-node"
    mv "$SOURCE_FIXTURE/bin/oracle-signer" "$EXTERNAL_TARGET/release/oracle-signer"
    cat > "$MOCK/cargo" <<'CARGO'
#!/bin/sh
[ "$*" = 'build --locked --release --bins' ] || exit 98
printf '%s\n' "$*" > "$INSTALL_FIXTURE/cargo-arguments"
CARGO
    chmod 755 "$MOCK/cargo"
    env PATH="$MOCK:/usr/sbin:/usr/bin:/sbin:/bin" CARGO_TARGET_DIR="$EXTERNAL_TARGET" \
        ORACLE_INSTALL_TEST_MODE=1 ORACLE_INSTALL_TEST_ROOT="$INSTALL_FIXTURE" \
        sh "$SOURCE_FIXTURE/install.sh" --software-only > "$INSTALL_FIXTURE/output" 2>&1 || {
            cat "$INSTALL_FIXTURE/output" >&2; fail 'Managed external source-target fixture failed';
        }
    grep -Fx 'build --locked --release --bins' "$INSTALL_FIXTURE/cargo-arguments" >/dev/null
    for EXECUTABLE in oracle-node oracle-signer; do
        cmp "$EXTERNAL_TARGET/release/$EXECUTABLE" "$INSTALL_FIXTURE/opt/oracle-node2/bin/$EXECUTABLE"
    done
    test ! -e "$INSTALL_FIXTURE/var/lib/oracle-node2/wallet.json"
    if grep -E '^systemctl |^kaspa-setup ' "$INSTALL_FIXTURE/commands"; then fail 'Managed source installation touched services or RPC'; fi
    passed 'managed source install stages the validated node and signer from an external Cargo target'

fi
printf '%s total installer checks passed\n' "$COUNT"
