#!/bin/sh
# Managed host installation. Keys are created only by an explicit operator command.
set -eu
[ "$#" -eq 4 ] || { echo 'Usage: install-system.sh /source/project node-source signer-source true|false' >&2; exit 2; }
PROJECT=$1
NODE_SOURCE=$2
SIGNER_SOURCE=$3
SOFTWARE_ONLY=$4
fail() { echo "System installation: $*" >&2; exit 1; }
[ "$(/usr/bin/id -u)" = 0 ] || fail 'Root is required; run sudo sh install.sh.'
case "$SOFTWARE_ONLY" in true|false) ;; *) fail 'Invalid software-only setting.' ;; esac
TEST_ROOT=${ORACLE_INSTALL_TEST_ROOT:-}
if [ -n "$TEST_ROOT" ] || [ "${ORACLE_INSTALL_TEST_MODE:-}" = 1 ]; then
    [ "${ORACLE_INSTALL_TEST_MODE:-}" = 1 ] && [ -n "$TEST_ROOT" ] || fail 'Both isolated test settings are required.'
    case "$TEST_ROOT" in /tmp/oracle-system-install-test.*) ;; *) fail 'Invalid isolated test root.' ;; esac
    case "${TEST_ROOT##*/}" in *[!a-zA-Z0-9._-]*) fail 'Invalid test directory name.' ;; esac
    [ "$(dirname "$TEST_ROOT")" = /tmp ] && [ ! -L "$TEST_ROOT" ] && [ -d "$TEST_ROOT" ] || fail 'Invalid isolated test directory.'
    [ "$(readlink -f "$TEST_ROOT")" = "$TEST_ROOT" ] || fail 'Test directory must be canonical.'
    [ "$(/usr/bin/stat -c %u "$TEST_ROOT")" = 0 ] && [ "$(/usr/bin/stat -c %a "$TEST_ROOT")" = 700 ] || fail 'Test directory must be root-owned and mode0700.'
else
    PATH=/usr/sbin:/usr/bin:/sbin:/bin
    export PATH
fi
PREFIX=$TEST_ROOT/opt/oracle-node2
CONFIG_DIR=$TEST_ROOT/etc/oracle-node2
CONFIG=$CONFIG_DIR/config.json
STATE=$TEST_ROOT/var/lib/oracle-node2
UNIT_DIR=$TEST_ROOT/etc/systemd/system
UNIT=$UNIT_DIR/oracle-node2.service
ACCOUNT=oracle-node2
command -v python3 >/dev/null 2>&1 || fail 'python3 is required for safe system configuration validation.'
for COMMAND in getent groupadd useradd install stat; do command -v "$COMMAND" >/dev/null 2>&1 || fail "Required command missing: $COMMAND"; done
secure_root_path() {
    CHECK=$1
    while :; do
        [ ! -L "$CHECK" ] || fail "Symlink rejected: $CHECK"
        if [ -e "$CHECK" ]; then
            OWNER=$(/usr/bin/stat -c %u "$CHECK")
            MODE=$(/usr/bin/stat -c %a "$CHECK")
            [ "$OWNER" = 0 ] && [ $((0$MODE & 022)) -eq 0 ] || fail "Root ownership and non-writable group/other permissions required: $CHECK"
        fi
        [ "$CHECK" != / ] || break
        if [ -n "$TEST_ROOT" ] && [ "$CHECK" = "$TEST_ROOT" ]; then break; fi
        CHECK=$(dirname "$CHECK")
    done
}
for TARGET in "$PREFIX" "$PREFIX/bin" "$CONFIG_DIR" "$CONFIG" "$UNIT_DIR"; do secure_root_path "$TARGET"; done
secure_root_path "$(dirname "$STATE")"
# Check protocol/DB identity before accounts, directories or executables change.
python3 "$PROJECT/tools/manage-signer.py" --check-update "$CONFIG"
# Never reinterpret an old in-prefix/other-profile installation as a fresh wallet.
if [ ! -e "$CONFIG" ]; then
    for LEGACY in "$PREFIX/config.json" "$PREFIX/state/wallet.json" "$PREFIX/state/attested-v4.sqlite3" "$PREFIX/state/jobs.sqlite3" "$TEST_ROOT/etc/oracle-node/config.json" "$PROJECT/.local/installation/config.json" "$PROJECT/.local/installation/state"; do
        [ ! -e "$LEGACY" ] && [ ! -L "$LEGACY" ] || fail 'An earlier installation was found. Preserve its wallet, credentials and complete journals; restore the matching configuration and review the existing layout before installation.'
    done
fi
# No installed code path may redirect an update into runtime data.
if [ -d "$PREFIX" ]; then
    python3 - "$PREFIX" <<'PY'
import os,stat,sys
for base,dirs,files in os.walk(sys.argv[1],followlinks=False):
    for name in ['.']+dirs+files:
        p=base if name=='.' else os.path.join(base,name)
        s=os.lstat(p)
        if stat.S_ISLNK(s.st_mode) or s.st_uid!=0 or s.st_mode&0o022:
            raise SystemExit('Unsafe existing installation path; use a separately reviewed migration.')
PY
fi
GROUP_ENTRY=$(getent group "$ACCOUNT") || GROUP_ENTRY=
if [ -z "$GROUP_ENTRY" ]; then
    groupadd --system "$ACCOUNT"
    GROUP_ENTRY=$(getent group "$ACCOUNT") || fail 'Unable to inspect the new Oracle group.'
fi
GROUP_ID=$(printf '%s\n' "$GROUP_ENTRY" | cut -d: -f3)
case "$GROUP_ID" in ''|*[!0-9]*) fail 'Invalid Oracle group identity.' ;; esac
[ "$GROUP_ID" -ne 0 ] || fail 'Oracle must not use the root group.'
USER_ENTRY=$(getent passwd "$ACCOUNT") || USER_ENTRY=
if [ -z "$USER_ENTRY" ]; then
    [ ! -e "$STATE" ] && [ ! -L "$STATE" ] || fail 'Existing state has no matching Oracle account; no data was adopted or changed.'
    useradd --system --gid "$ACCOUNT" --home-dir "$STATE" --no-create-home --shell /usr/sbin/nologin "$ACCOUNT"
    USER_ENTRY=$(getent passwd "$ACCOUNT") || fail 'Unable to inspect the new Oracle user.'
fi
USER_ID=$(printf '%s\n' "$USER_ENTRY" | cut -d: -f3)
USER_GROUP=$(printf '%s\n' "$USER_ENTRY" | cut -d: -f4)
USER_HOME=$(printf '%s\n' "$USER_ENTRY" | cut -d: -f6)
USER_SHELL=$(printf '%s\n' "$USER_ENTRY" | cut -d: -f7)
case "$USER_ID" in ''|*[!0-9]*) fail 'Invalid Oracle user identity.' ;; esac
[ "$USER_ID" -ne 0 ] && [ "$USER_GROUP" = "$GROUP_ID" ] && [ "$USER_HOME" = "$STATE" ] || fail 'Existing Oracle account has incompatible ownership or home; it was left unchanged.'
case "$USER_SHELL" in /usr/sbin/nologin|/sbin/nologin|/bin/false) ;; *) fail 'Oracle requires a dedicated account without an interactive shell.' ;; esac
if [ -e "$CONFIG_DIR" ]; then
    [ -d "$CONFIG_DIR" ] && [ "$(/usr/bin/stat -c %g "$CONFIG_DIR")" = "$GROUP_ID" ] && [ "$(/usr/bin/stat -c %a "$CONFIG_DIR")" = 750 ] || fail 'Existing configuration directory must be root-owned, Oracle-group-accessible mode0750; it was left unchanged.'
fi
if [ -e "$STATE" ] || [ -L "$STATE" ]; then
    [ ! -L "$STATE" ] && [ -d "$STATE" ] || fail 'Oracle state must be a real private directory.'
    [ "$(/usr/bin/stat -c %u "$STATE")" = "$USER_ID" ] && [ "$(/usr/bin/stat -c %g "$STATE")" = "$GROUP_ID" ] && [ "$(/usr/bin/stat -c %a "$STATE")" = 700 ] || fail 'Existing Oracle state must already belong to its dedicated user with mode0700; it was left unchanged.'
else
    install -d -m 700 -o "$USER_ID" -g "$GROUP_ID" "$STATE"
fi
for PRIVATE in wallet.json attested-v4.sqlite3 attested-v4.sqlite3-wal attested-v4.sqlite3-shm credentials.json; do
    FILE=$STATE/$PRIVATE
    [ ! -L "$FILE" ] || fail "Symlink runtime file rejected: $PRIVATE"
    if [ -e "$FILE" ]; then
        [ -f "$FILE" ] && [ "$(/usr/bin/stat -c %u "$FILE")" = "$USER_ID" ] && [ $((0$(/usr/bin/stat -c %a "$FILE") & 077)) -eq 0 ] || fail "Unsafe runtime file was left unchanged: $PRIVATE"
    fi
done
if [ -e "$CONFIG" ]; then
    [ -f "$CONFIG" ] && [ "$(/usr/bin/stat -c %g "$CONFIG")" = "$GROUP_ID" ] && [ "$(/usr/bin/stat -c %a "$CONFIG")" = 640 ] || fail 'Existing configuration must be root-owned, Oracle-group-readable mode0640; it was left unchanged.'
    python3 - "$CONFIG" "$STATE" "$PREFIX" <<'PY'
import json,sys
with open(sys.argv[1],encoding='utf-8') as f:cfg=json.load(f)
expected={'network':'kaspa-mainnet','wallet':sys.argv[2]+'/wallet.json','database':sys.argv[2]+'/attested-v4.sqlite3','compiler':sys.argv[3]+'/bin/silverc'}
if not isinstance(cfg,dict) or any(cfg.get(k)!=v for k,v in expected.items()):
    raise SystemExit('Existing configuration paths differ from the managed system layout; no data was migrated. Keep the existing installation untouched and review its explicit protocol/path migration separately.')
PY
else
    install -d -m 750 -o 0 -g "$GROUP_ID" "$CONFIG_DIR"
    (umask 077; set -C; sed -e "s|\"database\": \"state/attested-v4.sqlite3\"|\"database\": \"$STATE/attested-v4.sqlite3\"|" -e "s|\"wallet\": \"state/wallet.json\"|\"wallet\": \"$STATE/wallet.json\"|" -e "s|\"compiler\": \"bin/silverc\"|\"compiler\": \"$PREFIX/bin/silverc\"|" "$PROJECT/config.example.json" > "$CONFIG")
    chown "0:$GROUP_ID" "$CONFIG"
    chmod 640 "$CONFIG"
fi
# Local signer identity and data are separate from the worker and Kaspa.
SIGNER_ACCOUNT=oracle-signer2
SIGNER_STATE=$TEST_ROOT/var/lib/oracle-node2-signer
CREDENTIALS=$TEST_ROOT/var/lib/oracle-node2-credentials
SIGNER_CONFIG=$CONFIG_DIR/signer.json
SIGNER_GROUP_ENTRY=$(getent group "$SIGNER_ACCOUNT") || SIGNER_GROUP_ENTRY=
if [ -z "$SIGNER_GROUP_ENTRY" ]; then groupadd --system "$SIGNER_ACCOUNT"; SIGNER_GROUP_ENTRY=$(getent group "$SIGNER_ACCOUNT"); fi
SIGNER_GROUP_ID=$(printf '%s\n' "$SIGNER_GROUP_ENTRY" | cut -d: -f3)
case "$SIGNER_GROUP_ID" in ''|*[!0-9]*) fail 'Invalid signer group.' ;; esac
[ "$SIGNER_GROUP_ID" -ne 0 ] && [ "$SIGNER_GROUP_ID" != "$GROUP_ID" ] || fail 'Signer needs a separate private group.'
SIGNER_ENTRY=$(getent passwd "$SIGNER_ACCOUNT") || SIGNER_ENTRY=
if [ -z "$SIGNER_ENTRY" ]; then
    [ ! -e "$SIGNER_STATE" ] && [ ! -L "$SIGNER_STATE" ] || fail 'Signer state exists without its account; no data was adopted.'
    useradd --system --gid "$SIGNER_ACCOUNT" --home-dir "$SIGNER_STATE" --no-create-home --shell /usr/sbin/nologin "$SIGNER_ACCOUNT"
    SIGNER_ENTRY=$(getent passwd "$SIGNER_ACCOUNT")
fi
SIGNER_ID=$(printf '%s\n' "$SIGNER_ENTRY" | cut -d: -f3)
case "$SIGNER_ID" in ''|*[!0-9]*) fail 'Invalid signer account.' ;; esac
[ "$SIGNER_ID" -ne 0 ] && [ "$SIGNER_ID" != "$USER_ID" ] && [ "$(printf '%s\n' "$SIGNER_ENTRY" | cut -d: -f4)" = "$SIGNER_GROUP_ID" ] && [ "$(printf '%s\n' "$SIGNER_ENTRY" | cut -d: -f6)" = "$SIGNER_STATE" ] || fail 'Existing signer account is incompatible.'
case "$(printf '%s\n' "$SIGNER_ENTRY" | cut -d: -f7)" in /usr/sbin/nologin|/sbin/nologin|/bin/false) ;; *) fail 'Signer account must not have an interactive shell.' ;; esac
secure_root_path "$(dirname "$SIGNER_STATE")"
for PRIVATE_DIR in "$SIGNER_STATE" "$CREDENTIALS"; do
    if [ "$PRIVATE_DIR" = "$SIGNER_STATE" ]; then PRIVATE_OWNER=$SIGNER_ID; PRIVATE_GROUP=$SIGNER_GROUP_ID; else PRIVATE_OWNER=0; PRIVATE_GROUP=0; fi
    if [ -e "$PRIVATE_DIR" ] || [ -L "$PRIVATE_DIR" ]; then
        [ ! -L "$PRIVATE_DIR" ] && [ -d "$PRIVATE_DIR" ] && [ "$(/usr/bin/stat -c %u:%g:%a "$PRIVATE_DIR")" = "$PRIVATE_OWNER:$PRIVATE_GROUP:700" ] || fail 'Unsafe signer directory was left unchanged.'
    else install -d -m 700 -o "$PRIVATE_OWNER" -g "$PRIVATE_GROUP" "$PRIVATE_DIR"; fi
done
secure_root_path "$SIGNER_CONFIG"
python3 - "$CONFIG" "$SIGNER_CONFIG" "$USER_ID" "$GROUP_ID" "$SIGNER_GROUP_ID" "$SIGNER_STATE" "$TEST_ROOT" <<'SIGNERJSON'
import json,os,sys
from pathlib import Path
worker,output,uid,gid,sgid,state,root=sys.argv[1:]
cfg=json.loads(Path(worker).read_text())
expected={'socket_path':root+'/run/oracle-node2-signer/sign.sock','journal_path':state+'/signer-attested-v4.sqlite3','public_wallet_path':str(Path(output).parent/'wallet-public.json'),'worker_uid':int(uid),'socket_group':int(gid),'rpc_server':cfg['rpc_server'],'compiler':cfg['compiler'],'max_fee_sompi':int(cfg.get('max_fee_sompi',25000000))}
p=Path(output)
if p.exists():
    st=p.stat()
    if st.st_uid!=0 or st.st_gid!=int(sgid) or st.st_mode&0o777!=0o640 or json.loads(p.read_text())!=expected: raise SystemExit('Existing signer policy differs; review it explicitly before update.')
else:
    fd=os.open(p,os.O_WRONLY|os.O_CREAT|os.O_EXCL|os.O_NOFOLLOW,0o640)
    with os.fdopen(fd,'w') as f: json.dump(expected,f,indent=2);f.write('\n');f.flush();os.fsync(f.fileno())
    os.chown(p,0,int(sgid))
SIGNERJSON
# Existing root-owned signer policy must match before any executable changes.
install -d -m 755 "$PREFIX" "$PREFIX/bin"
case "$NODE_SOURCE" in /*) ;; *) NODE_SOURCE=$PROJECT/$NODE_SOURCE ;; esac
case "$SIGNER_SOURCE" in /*) ;; *) SIGNER_SOURCE=$PROJECT/$SIGNER_SOURCE ;; esac
sh "$PROJECT/tools/stage-executables.sh" "$PREFIX/bin" "$NODE_SOURCE" "$SIGNER_SOURCE" "$PROJECT/bin/silverc"
install -d -m 755 "$PREFIX/libexec"
install -m 755 "$PROJECT/tools/manage-signer.py" "$PREFIX/libexec/oracle-wallet-provision"
# Fixture mode never touches the host's real credential store.
if [ -z "$TEST_ROOT" ] && [ "${ORACLE_INSTALL_NO_HOST_KEY:-0}" != 1 ]; then "$PREFIX/libexec/oracle-wallet-provision" --config "$SIGNER_CONFIG" provision; fi
install -m 644 "$PROJECT/LICENSE" "$PREFIX/LICENSE"
cp -R "$PROJECT/third_party" "$PREFIX/"
mkdir -p "$PREFIX/packages" "$PREFIX/docs"
cp -R "$PROJECT/packages/compiler-sources" "$PREFIX/packages/"
cp "$PROJECT/docs/CONTRACT-SECURITY.md" "$PROJECT/docs/LIMITS.md" "$PROJECT/docs/UPGRADE.md" "$PREFIX/docs/"
if [ "$SOFTWARE_ONLY" = false ]; then
    command -v systemctl >/dev/null 2>&1 || fail 'systemd is required for managed service installation.'
    for ROOT_DIR in "$TEST_ROOT/etc/systemd/system" "$TEST_ROOT/run/systemd/system" "$TEST_ROOT/usr/lib/systemd/system" "$TEST_ROOT/lib/systemd/system"; do
        [ ! -e "$ROOT_DIR/oracle-node2.service.d" ] && [ ! -L "$ROOT_DIR/oracle-node2.service.d" ] || fail 'Existing Oracle service overrides require explicit review; none were changed.'
    done
    EXPECTED=$(mktemp "${TMPDIR:-/tmp}/oracle-system-unit.XXXXXX")
    LEGACY=$(mktemp "${TMPDIR:-/tmp}/oracle-legacy-unit.XXXXXX")
    trap 'rm -f "$EXPECTED" "$LEGACY"' EXIT HUP INT TERM
    for SERVICE in oracle-node2.service oracle-node2-signer.service; do
        TARGET=$UNIT_DIR/$SERVICE
        sed -e "s|/opt/oracle-node2|$PREFIX|g" -e "s|/etc/oracle-node2|$CONFIG_DIR|g" -e "s|/var/lib/oracle-node2|$STATE|g" -e "s|/run/oracle-node2|$TEST_ROOT/run/oracle-node2|g" "$PROJECT/tools/$SERVICE" > "$EXPECTED"
        if [ -e "$TARGET" ] || [ -L "$TARGET" ]; then
            secure_root_path "$TARGET"
            if ! cmp -s "$EXPECTED" "$TARGET"; then
                [ "$SERVICE" = oracle-node2.service ] || fail 'Existing signer service differs; it was left unchanged.'
                # Recognize the exact previous signer-coupled unit, then the
                # earlier public-worker unit. Never adopt arbitrary service edits.
                sed '/^After=/a Requires=oracle-node2-signer.service' "$EXPECTED" | sed 's/^Wants=network-online.target oracle-node2-signer.service$/Wants=network-online.target/' > "$LEGACY"
                if ! cmp -s "$LEGACY" "$TARGET"; then
                    sed '/^Requires=oracle-node2-signer.service$/d; /^ConditionPathExists=.*wallet-ready$/d; /^InaccessiblePaths=/d; /^PrivateDevices=yes$/d; s/ oracle-node2-signer.service$//' "$EXPECTED" > "$LEGACY"
                    cmp -s "$LEGACY" "$TARGET" || fail 'Existing Oracle service differs; it was left unchanged.'
                fi
                install -m 644 "$EXPECTED" "$TARGET"
                systemctl daemon-reload
            fi
        else
            install -d -m 755 "$UNIT_DIR"
            (umask 022; set -C; cat "$EXPECTED" > "$TARGET")
            systemctl daemon-reload
        fi
    done
    sh "$PROJECT/tools/setup-kaspa.sh" "$PREFIX" "$CONFIG"
fi
printf 'System software: %s\nPersistent configuration: %s\nPrivate state: %s\n' "$PREFIX" "$CONFIG" "$STATE"
printf 'No wallet was created. Initialize once explicitly:\n  sudo %s/bin/oracle-node --config %s --wallet-init\n' "$PREFIX" "$CONFIG"
printf 'Migrate an existing wallet without changing its identity:\n  sudo %s/libexec/oracle-wallet-provision --config %s migrate\n' "$PREFIX" "$SIGNER_CONFIG"
printf 'After reviewing configuration and wallet, start explicitly:\n  sudo systemctl enable --now oracle-node2-signer.service oracle-node2.service\n'
if [ "$SOFTWARE_ONLY" = true ]; then printf '%s\n' 'Software-only: no RPC, service unit, reload, enable or start was performed.'; fi
