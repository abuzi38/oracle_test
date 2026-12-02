#!/bin/sh
# Reuse a compatible endpoint; install a separate managed node only when absent.
# This helper never changes the Oracle configuration, wallet or database.
set -eu
[ "$#" -eq 2 ] || { echo 'Usage: sh tools/setup-kaspa.sh /absolute/prefix /absolute/config.json' >&2; exit 2; }
PREFIX=$1
CONFIG=$2
fail() { echo "Kaspa setup: $*" >&2; exit 1; }
absolute() {
    case "$1" in /*) ;; *) fail 'Absolute paths are required.' ;; esac
    case "$1/" in *'/../'*|*'/./'*|*'//'*) fail 'Canonical paths without dot components are required.' ;; esac
}
absolute "$PREFIX"
absolute "$CONFIG"
TEST_ROOT=${ORACLE_SETUP_KASPA_TEST_ROOT:-}
if [ -n "$TEST_ROOT" ] || [ "${ORACLE_SETUP_KASPA_TEST_MODE:-}" = 1 ]; then
    [ "${ORACLE_SETUP_KASPA_TEST_MODE:-}" = 1 ] && [ -n "$TEST_ROOT" ] || fail 'Both explicit test settings are required.'
    absolute "$TEST_ROOT"
    case "$TEST_ROOT" in /tmp/oracle-kaspa-setup-test.*) ;; *) fail 'Invalid isolated test root.' ;; esac
    [ "$(dirname "$TEST_ROOT")" = /tmp ] && [ ! -L "$TEST_ROOT" ] && [ -d "$TEST_ROOT" ] || fail 'Invalid isolated test directory.'
    [ "$(readlink -f "$TEST_ROOT")" = "$TEST_ROOT" ] || fail 'Test root must be canonical.'
    [ "$(/usr/bin/stat -c %u "$TEST_ROOT")" = "$(/usr/bin/id -u)" ] && [ "$(/usr/bin/stat -c %a "$TEST_ROOT")" = 700 ] || fail 'Test directory must be owner-only.'
    APP=$TEST_ROOT/opt/oracle-node2-kaspa
    UNIT_DIR=$TEST_ROOT/etc/systemd/system
    STATE_DIR=$TEST_ROOT/var/lib/oracle-node2-kaspa
    PRIVATE_STATE_DIR=$TEST_ROOT/var/lib/private/oracle-node2-kaspa
else
    PATH=/usr/sbin:/usr/bin:/sbin:/bin
    export PATH
    APP=/opt/oracle-node2-kaspa
    UNIT_DIR=/etc/systemd/system
    STATE_DIR=/var/lib/oracle-node2-kaspa
    PRIVATE_STATE_DIR=/var/lib/private/oracle-node2-kaspa
fi
UNIT=oracle-node2-kaspad.service
UNIT_PATH=$UNIT_DIR/$UNIT
BINARY=$APP/bin/kaspad
NODE=$PREFIX/bin/oracle-node
[ -x "$NODE" ] && [ -f "$CONFIG" ] || fail 'Installed Oracle executable and configuration are required.'
# A root install must not execute a binary or consume configuration controlled by
# another user. Check every existing ancestor, rather than only the final file.
secure_path() {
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
if [ "$(/usr/bin/id -u)" = 0 ]; then
    secure_path "$NODE"
    secure_path "$CONFIG"
fi
ENDPOINT=$("$NODE" --config "$CONFIG" --kaspa-endpoint) || fail 'Unable to read the configured Kaspa endpoint.'
probe() {
    CODE=0
    "$NODE" --config "$CONFIG" --kaspa-probe || CODE=$?
}
interrupted() {
    echo 'Kaspa setup interrupted. An already started synchronization service remains running; rerun the installer to check it.' >&2
    exit 130
}
trap interrupted INT TERM HUP
wait_ready() {
    GRACE=$1
    while :; do
        probe
        case "$CODE" in
            0) echo 'Kaspa is ready. The Oracle can use the configured endpoint.'; return ;;
            10) echo 'Kaspa is present and synchronizing; waiting for readiness.'; GRACE=0 ;;
            11) [ "$GRACE" -gt 0 ] || fail 'Configured Kaspa RPC is unreachable; no second node was started.'; GRACE=$((GRACE - 1)) ;;
            *) fail "Kaspa endpoint is incompatible or not safely usable (probe exit $CODE)." ;;
        esac
        sleep 10
    done
}
probe
case "$CODE" in
    0) echo 'Existing Kaspa endpoint is ready; reusing it without changes.'; exit 0 ;;
    10) wait_ready 0; exit 0 ;;
    11) ;;
    *) fail "Existing endpoint is incompatible or not safely usable (probe exit $CODE); it was left unchanged." ;;
esac
[ "$ENDPOINT" = 127.0.0.1:16110 ] || fail 'The configured endpoint is unreachable. Repair it explicitly; automatic local fallback is disabled.'
# Managed Kaspa state must remain independent of the Oracle software and config.
# Existing endpoints above are reused without adopting or moving their data.
for STATE in "$STATE_DIR" "$PRIVATE_STATE_DIR"; do
    case "$STATE/" in "$PREFIX/"*) fail 'Managed Kaspa state must be outside the Oracle software prefix.' ;; esac
    case "$PREFIX/" in "$STATE/"*) fail 'Oracle software must not be installed inside managed Kaspa state.' ;; esac
    case "$CONFIG" in "$STATE"|"$STATE/"*) fail 'Oracle configuration must be outside managed Kaspa state.' ;; esac
done
[ "$(uname -s)" = Linux ] && [ "$(uname -m)" = x86_64 ] || fail 'Automatic Kaspa installation requires Linux x86_64.'
[ "$(/usr/bin/id -u)" = 0 ] || fail 'No usable Kaspa endpoint found. Run this setup as root to install a managed node.'
command -v systemctl >/dev/null 2>&1 && command -v pgrep >/dev/null 2>&1 || fail 'systemd and process inspection are required; install or configure Kaspa explicitly.'
if [ -z "$TEST_ROOT" ]; then [ -d /run/systemd/system ] || fail 'A running systemd instance is required.'; fi
secure_path "$APP"
secure_path "$UNIT_PATH"
EXPECTED=$(mktemp "${TMPDIR:-/tmp}/oracle-kaspa-unit.XXXXXX")
trap 'rm -f "$EXPECTED"' EXIT
trap 'rm -f "$EXPECTED"; interrupted' INT TERM HUP
LEGACY_EXPECTED=$(mktemp "${TMPDIR:-/tmp}/oracle-kaspa-unit-legacy.XXXXXX")
trap 'rm -f "$EXPECTED" "$LEGACY_EXPECTED"' EXIT
trap 'rm -f "$EXPECTED" "$LEGACY_EXPECTED"; interrupted' INT TERM HUP
cat > "$EXPECTED" <<UNITFILE
# Managed by Oracle Node Rust setup-kaspa.sh; do not replace with a foreign unit.
[Unit]
Description=Kaspa node managed by Oracle Node 2
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
DynamicUser=yes
User=oracle-node2-kaspad
StateDirectory=oracle-node2-kaspa
StateDirectoryMode=0700
ExecStart=$BINARY --appdir=/var/lib/oracle-node2-kaspa --utxoindex --rpclisten=127.0.0.1:16110 --listen=127.0.0.1:16111 --disable-upnp --maxinpeers=0 --outpeers=8 --nologfiles
Restart=on-failure
RestartSec=5
NoNewPrivileges=yes
PrivateTmp=yes
ProtectSystem=strict
ProtectHome=yes
InaccessiblePaths=-/var/lib/oracle-node2 -/etc/oracle-node2
UMask=0077

[Install]
WantedBy=multi-user.target
UNITFILE
# The previous exact managed unit already used its own DynamicUser and external
# state. Recognize it without rewriting its service, permissions or existing data.
sed '/^User=oracle-node2-kaspad$/d; /^StateDirectoryMode=0700$/d; /^InaccessiblePaths=-\/var\/lib\/oracle-node2 -\/etc\/oracle-node2$/d' "$EXPECTED" > "$LEGACY_EXPECTED"
MANAGED=0
if [ -e "$UNIT_PATH" ]; then
    if ! cmp -s "$EXPECTED" "$UNIT_PATH"; then
        cmp -s "$LEGACY_EXPECTED" "$UNIT_PATH" || fail 'An existing managed-name unit differs from the expected unit; inspect it before continuing.'
        echo 'Existing exact legacy managed Kaspa unit is retained without changing its user or data.'
    fi
    secure_path "$BINARY"
    [ -x "$BINARY" ] || fail 'Existing managed unit has no valid root-owned executable.'
    MANAGED=1
fi
UNITS=$(systemctl list-unit-files --no-legend --no-pager '*kaspa*') || fail 'Unable to inspect existing Kaspa services.'
while IFS= read -r LINE; do
    [ -n "$LINE" ] || continue
    set -- $LINE
    case "$1" in
        "$UNIT") [ "$MANAGED" -eq 1 ] || fail 'Existing Kaspa unit cannot be safely identified.' ;;
        *) fail "Existing Kaspa unit detected ($1); use or configure it instead of installing another node." ;;
    esac
done <<UNITLIST
$UNITS
UNITLIST
# Validate effective unit identity as well as on-disk content: drop-ins or a
# differently loaded fragment can override an apparently correct file.
check_overrides() {
    DROP_INS=$(systemctl show "$UNIT" -p DropInPaths --value) || fail 'Unable to inspect Kaspa unit overrides.'
    [ -z "$DROP_INS" ] || fail 'Kaspa unit drop-ins exist; inspect them before continuing.'
    FRAGMENT=$(systemctl show "$UNIT" -p FragmentPath --value) || fail 'Unable to inspect the effective Kaspa unit.'
    if [ -e "$UNIT_PATH" ]; then
        [ "$FRAGMENT" = "$UNIT_PATH" ] || fail 'The effective Kaspa unit does not match the managed file.'
    else
        [ -z "$FRAGMENT" ] || fail 'An existing effective Kaspa unit was found; it was left unchanged.'
    fi
    if [ -n "$TEST_ROOT" ]; then
        OVERRIDE_ROOTS="$TEST_ROOT/etc/systemd/system $TEST_ROOT/run/systemd/system $TEST_ROOT/usr/lib/systemd/system $TEST_ROOT/lib/systemd/system"
    else
        OVERRIDE_ROOTS='/etc/systemd/system /run/systemd/system /usr/lib/systemd/system /lib/systemd/system'
    fi
    for OVERRIDE_ROOT in $OVERRIDE_ROOTS; do
        DROP_DIR=$OVERRIDE_ROOT/$UNIT.d
        [ ! -e "$DROP_DIR" ] && [ ! -L "$DROP_DIR" ] || fail 'Kaspa unit override directory exists; it was left unchanged.'
    done
}
check_overrides
ALLOWED_PID=0
if [ "$MANAGED" -eq 1 ]; then
    ALLOWED_PID=$(systemctl show "$UNIT" -p MainPID --value) || fail 'Unable to inspect the managed Kaspa process.'
fi
for NAME in kaspad kaspad-run; do
    STATUS=0
    PIDS=$(pgrep -x "$NAME") || STATUS=$?
    [ "$STATUS" -le 1 ] || fail 'Unable to inspect existing Kaspa processes.'
    for PID in $PIDS; do
        [ "$MANAGED" -eq 1 ] && [ "$PID" = "$ALLOWED_PID" ] && [ "$PID" != 0 ] || fail 'An existing Kaspa process was detected; configure its RPC instead of starting another node.'
    done
done
check_ports() {
    for PORT in 16110 16111; do
        PORT_STATUS=0
        "$NODE" --kaspa-port-check "127.0.0.1:$PORT" || PORT_STATUS=$?
        [ "$PORT_STATUS" -eq 0 ] || fail "Kaspa port $PORT is occupied or cannot be inspected; no second node was started."
    done
}
if [ "$MANAGED" -eq 0 ] || [ "$ALLOWED_PID" = 0 ]; then check_ports; fi
check_new_state() {
    # DynamicUser/StateDirectory must never adopt, chown or reuse foreign data.
    for STATE in "$STATE_DIR" "$PRIVATE_STATE_DIR"; do
        [ ! -e "$STATE" ] && [ ! -L "$STATE" ] || fail 'Existing Kaspa state directory was found; configure it explicitly instead of creating a second node.'
    done
}
check_static_identity() {
    # DynamicUser reuses a pre-existing static account of the same name.
    command -v getent >/dev/null 2>&1 || fail 'Account inspection is required before creating a managed Kaspa service.'
    LOOKUP_STATUS=0
    KASPA_ACCOUNT=$(getent passwd oracle-node2-kaspad) || LOOKUP_STATUS=$?
    case "$LOOKUP_STATUS" in 2) return ;; 0) ;; *) fail 'Unable to inspect the managed Kaspa identity.' ;; esac
    KASPA_UID=$(printf '%s\n' "$KASPA_ACCOUNT" | cut -d: -f3)
    case "$KASPA_UID" in ''|*[!0-9]*) fail 'Invalid managed Kaspa identity.' ;; esac
    [ "$KASPA_UID" -ne 0 ] || fail 'Managed Kaspa must not use a root identity.'
    LOOKUP_STATUS=0
    ORACLE_ACCOUNT=$(getent passwd oracle-node2) || LOOKUP_STATUS=$?
    case "$LOOKUP_STATUS" in
        0) ORACLE_UID=$(printf '%s\n' "$ORACLE_ACCOUNT" | cut -d: -f3)
           case "$ORACLE_UID" in ''|*[!0-9]*) fail 'Invalid Oracle identity.' ;; esac
           [ "$KASPA_UID" -ne "$ORACLE_UID" ] || fail 'Managed Kaspa must not share the Oracle user identity.' ;;
        2) ;;
        *) fail 'Unable to inspect the Oracle identity.' ;;
    esac
}
if [ "$MANAGED" -eq 0 ]; then
    check_static_identity
    if command -v kaspad >/dev/null 2>&1; then
        fail 'An installed kaspad executable was found. Configure its RPC or existing installation explicitly instead of installing a second node.'
    fi
    # Keep the execution PATH restricted, but also inspect common manual
    # installation locations without executing any discovered binary.
    for LOCATION in /usr/local/bin/kaspad /usr/local/sbin/kaspad /opt/kaspa/kaspad /opt/rusty-kaspa/bin/kaspad; do
        CANDIDATE=${TEST_ROOT}$LOCATION
        [ ! -e "$CANDIDATE" ] && [ ! -L "$CANDIDATE" ] || fail 'An existing manual Kaspa installation was found; configure its RPC instead of installing another node.'
    done
    check_new_state
    if ! command -v unzip >/dev/null 2>&1; then
        command -v apt-get >/dev/null 2>&1 || fail 'Install unzip before continuing with automatic Kaspa installation.'
        apt-get update
        apt-get install -y unzip
        command -v unzip >/dev/null 2>&1 || fail 'unzip installation did not succeed.'
    fi
    mkdir -p "$APP/bin" "$UNIT_DIR"
    secure_path "$BINARY"
    [ ! -e "$BINARY" ] || fail 'An unmanaged Kaspa executable exists at the installation path; inspect it first.'
    "$NODE" --kaspa-download "$BINARY" || fail 'Verified Kaspa download failed; no service was created.'
    secure_path "$BINARY"
    [ -x "$BINARY" ] || fail 'Downloaded Kaspa executable is missing or not executable.'
    check_new_state
    # Recheck the destination immediately before creation; never replace a unit.
    [ ! -e "$UNIT_PATH" ] && [ ! -L "$UNIT_PATH" ] || fail 'Kaspa unit destination changed during installation.'
    (umask 022; set -C; cat "$EXPECTED" > "$UNIT_PATH") || fail 'Unable to create the managed unit without replacing an existing file.'
    systemctl daemon-reload
fi
# The download may take time. Recheck effective configuration and occupied
# ports immediately before asking systemd to start the new/non-running unit.
check_overrides
if [ "$MANAGED" -eq 0 ]; then check_new_state; fi
CURRENT_PID=$(systemctl show "$UNIT" -p MainPID --value) || fail 'Unable to inspect Kaspa before starting it.'
if [ "$CURRENT_PID" = 0 ]; then check_ports; fi
systemctl enable --now "$UNIT"
echo 'Managed Kaspa service started. First synchronization can take time.'
wait_ready 6
