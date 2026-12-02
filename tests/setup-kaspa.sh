#!/bin/sh
# Isolated shell regressions: all service/process/sleep/download commands are mocks.
set -eu
PROJECT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
SUITE=$(mktemp -d /tmp/oracle-kaspa-setup-suite.XXXXXX)
trap 'rm -rf "$SUITE"' EXIT HUP INT TERM
COUNT=0
new_case() {
    CASE_ROOT=$(mktemp -d /tmp/oracle-kaspa-setup-test.XXXXXX)
    printf '%s\n' "$CASE_ROOT" >> "$SUITE/roots"
    chmod 700 "$CASE_ROOT"
    mkdir -p "$CASE_ROOT/prefix/bin" "$CASE_ROOT/mock-bin"
    printf '%s\n' '{"rpc_server":"127.0.0.1:16110"}' > "$CASE_ROOT/config.json"
    chmod 600 "$CASE_ROOT/config.json"
    printf '%s\n' 0 > "$CASE_ROOT/probes"
    : > "$CASE_ROOT/commands"
    : > "$CASE_ROOT/units"
    export ORACLE_SETUP_KASPA_TEST_ROOT=$CASE_ROOT ORACLE_SETUP_KASPA_TEST_MODE=1
    export SETUP_FIXTURE=$CASE_ROOT
    export PATH=$CASE_ROOT/mock-bin:/usr/sbin:/usr/bin:/sbin:/bin
    cat > "$CASE_ROOT/prefix/bin/oracle-node" <<'NODE'
#!/bin/sh
set -eu
printf 'node %s\n' "$*" >> "$SETUP_FIXTURE/commands"
case "$1" in
 --config)
  case "$3" in
   --kaspa-endpoint) cat "$SETUP_FIXTURE/endpoint" 2>/dev/null || printf '%s\n' 127.0.0.1:16110 ;;
   --kaspa-probe)
    CODE=$(head -n 1 "$SETUP_FIXTURE/probes")
    [ -n "$CODE" ] || CODE=0
    tail -n +2 "$SETUP_FIXTURE/probes" > "$SETUP_FIXTURE/probes.next"
    mv "$SETUP_FIXTURE/probes.next" "$SETUP_FIXTURE/probes"
    exit "$CODE" ;;
  esac ;;
 --kaspa-port-check) [ ! -e "$SETUP_FIXTURE/port-busy" ] ;;
 --kaspa-download)
  [ ! -e "$SETUP_FIXTURE/download-fails" ] || exit 1
  printf '#!/bin/sh\nexit 0\n' > "$2"; chmod 755 "$2"
  if [ -e "$SETUP_FIXTURE/state-during-download" ]; then mkdir -p "$SETUP_FIXTURE/var/lib/oracle-node2-kaspa"; fi ;;
 *) exit 90 ;;
esac
NODE
    cat > "$CASE_ROOT/mock-bin/systemctl" <<'SYSTEMCTL'
#!/bin/sh
set -eu
printf 'systemctl %s\n' "$*" >> "$SETUP_FIXTURE/commands"
case "$1" in
 list-unit-files) cat "$SETUP_FIXTURE/units" ;;
 show)
  case "$4" in
   DropInPaths) cat "$SETUP_FIXTURE/dropins" 2>/dev/null || true ;;
   MainPID) cat "$SETUP_FIXTURE/managed-pid" 2>/dev/null || echo 0 ;;
   FragmentPath)
    if [ -e "$SETUP_FIXTURE/foreign-fragment" ]; then cat "$SETUP_FIXTURE/foreign-fragment";
    elif [ -e "$SETUP_FIXTURE/etc/systemd/system/oracle-node2-kaspad.service" ]; then echo "$SETUP_FIXTURE/etc/systemd/system/oracle-node2-kaspad.service"; fi ;;
   *) exit 92 ;;
  esac ;;
 daemon-reload|enable) exit 0 ;;
 *) exit 91 ;;
esac
SYSTEMCTL
    cat > "$CASE_ROOT/mock-bin/pgrep" <<'PGREP'
#!/bin/sh
[ ! -e "$SETUP_FIXTURE/process-inspection-fails" ] || exit 2
if [ -e "$SETUP_FIXTURE/process" ] && [ "$2" = kaspad ]; then cat "$SETUP_FIXTURE/process"; else exit 1; fi
PGREP
    cat > "$CASE_ROOT/mock-bin/sleep" <<'SLEEP'
#!/bin/sh
printf 'sleep %s\n' "$*" >> "$SETUP_FIXTURE/commands"
SLEEP
    cat > "$CASE_ROOT/mock-bin/unzip" <<'UNZIP'
#!/bin/sh
exit 0
UNZIP
    cat > "$CASE_ROOT/mock-bin/getent" <<'GETENT'
#!/bin/sh
case "$2" in
 oracle-node2-kaspad)
  [ -f "$SETUP_FIXTURE/kaspa-static-uid" ] || exit 2
  printf 'oracle-node2-kaspad:x:%s:995::/:/usr/sbin/nologin\n' "$(cat "$SETUP_FIXTURE/kaspa-static-uid")" ;;
 oracle-node2) printf 'oracle-node2:x:996:996::/:/usr/sbin/nologin\n' ;;
 *) exit 2 ;;
esac
GETENT
    chmod 755 "$CASE_ROOT/prefix/bin/oracle-node" "$CASE_ROOT/mock-bin/"*
}
run() {
    RESULT=0
    sh "$PROJECT/tools/setup-kaspa.sh" "$CASE_ROOT/prefix" "$CASE_ROOT/config.json" > "$CASE_ROOT/output" 2>&1 || RESULT=$?
}
passed() { COUNT=$((COUNT+1)); printf 'PASS %s\n' "$1"; }
reject_command() {
    if grep -E "$1" "$CASE_ROOT/commands" >/dev/null; then
        echo "Unexpected command matched: $1" >&2
        cat "$CASE_ROOT/commands" >&2
        exit 1
    fi
}
no_mutation() {
    reject_command 'systemctl (enable|daemon-reload)|node --kaspa-download'
    [ ! -e "$CASE_ROOT/etc/systemd/system/oracle-node2-kaspad.service" ]
}
cleanup() {
    if [ -f "$SUITE/roots" ]; then while IFS= read -r ROOT; do rm -rf "$ROOT"; done < "$SUITE/roots"; fi
    rm -rf "$SUITE"
}
trap cleanup EXIT HUP INT TERM
new_case; run; [ "$RESULT" = 0 ]; no_mutation; passed 'ready endpoint is reused without changes'
new_case; printf '10\n10\n0\n' > "$CASE_ROOT/probes"; run; [ "$RESULT" = 0 ]; no_mutation; grep 'sleep 10' "$CASE_ROOT/commands" >/dev/null; passed 'existing synchronizing node waits without installing'
new_case; echo example.com:17110 > "$CASE_ROOT/endpoint"; echo 11 > "$CASE_ROOT/probes"; run; [ "$RESULT" != 0 ]; no_mutation; passed 'unreachable custom endpoint never starts a local fallback'
new_case; echo 12 > "$CASE_ROOT/probes"; run; [ "$RESULT" != 0 ]; no_mutation; passed 'incompatible endpoint is left unchanged'
new_case; echo 11 > "$CASE_ROOT/probes"; echo 'kaspad.service disabled' > "$CASE_ROOT/units"; run; [ "$RESULT" != 0 ]; no_mutation; passed 'inactive existing Kaspa service prevents a second node'
new_case; echo 11 > "$CASE_ROOT/probes"; echo 1234 > "$CASE_ROOT/process"; run; [ "$RESULT" != 0 ]; no_mutation; passed 'existing Kaspa process prevents a second node'
new_case; echo 11 > "$CASE_ROOT/probes"; : > "$CASE_ROOT/process-inspection-fails"; run; [ "$RESULT" != 0 ]; no_mutation; passed 'process inspection failure stops installation'
new_case; echo 11 > "$CASE_ROOT/probes"; : > "$CASE_ROOT/port-busy"; run; [ "$RESULT" != 0 ]; no_mutation; passed 'occupied P2P port prevents installation'
new_case; printf '11\n11\n10\n0\n' > "$CASE_ROOT/probes"; cp "$CASE_ROOT/config.json" "$CASE_ROOT/config.before"; run; [ "$RESULT" = 0 ]; cmp "$CASE_ROOT/config.before" "$CASE_ROOT/config.json"; grep 'systemctl enable --now oracle-node2-kaspad.service' "$CASE_ROOT/commands" >/dev/null; [ -x "$CASE_ROOT/opt/oracle-node2-kaspa/bin/kaspad" ]; passed 'fresh isolated installation starts managed node and waits for sync'
UNIT_FILE=$CASE_ROOT/etc/systemd/system/oracle-node2-kaspad.service
grep -Fx 'DynamicUser=yes' "$UNIT_FILE" >/dev/null
grep -Fx 'User=oracle-node2-kaspad' "$UNIT_FILE" >/dev/null
grep -Fx 'StateDirectory=oracle-node2-kaspa' "$UNIT_FILE" >/dev/null
grep -Fx 'StateDirectoryMode=0700' "$UNIT_FILE" >/dev/null
grep -Fx 'InaccessiblePaths=-/var/lib/oracle-node2 -/etc/oracle-node2' "$UNIT_FILE" >/dev/null
grep -F -- '--appdir=/var/lib/oracle-node2-kaspa ' "$UNIT_FILE" >/dev/null
passed 'managed Kaspa has a separate dynamic identity and private external state'
# A second invocation recognizes only its exact own unit and executable.
printf '11\n10\n0\n' > "$CASE_ROOT/probes"; printf 'oracle-node2-kaspad.service enabled\n' > "$CASE_ROOT/units"; : > "$CASE_ROOT/commands"; run; [ "$RESULT" = 0 ]; reject_command 'node --kaspa-download'; passed 'exact managed installation is reused without a download'
sed '/^User=oracle-node2-kaspad$/d; /^StateDirectoryMode=0700$/d; /^InaccessiblePaths=-\/var\/lib\/oracle-node2 -\/etc\/oracle-node2$/d' "$UNIT_FILE" > "$CASE_ROOT/legacy-unit"
cp "$CASE_ROOT/legacy-unit" "$UNIT_FILE"
printf '11\n10\n0\n' > "$CASE_ROOT/probes"; : > "$CASE_ROOT/commands"; run; [ "$RESULT" = 0 ]; reject_command 'node --kaspa-download|systemctl daemon-reload'; cmp "$CASE_ROOT/legacy-unit" "$UNIT_FILE"; passed 'exact legacy isolated unit is retained without rewriting user or state'
printf '11\n' > "$CASE_ROOT/probes"; printf '\n# foreign change\n' >> "$CASE_ROOT/etc/systemd/system/oracle-node2-kaspad.service"; : > "$CASE_ROOT/commands"; run; [ "$RESULT" != 0 ]; reject_command 'systemctl enable'; passed 'modified managed-name unit is never replaced or started'
new_case; echo 11 > "$CASE_ROOT/probes"; : > "$CASE_ROOT/download-fails"; run; [ "$RESULT" != 0 ]; reject_command 'systemctl (enable|daemon-reload)'; [ ! -e "$CASE_ROOT/etc/systemd/system/oracle-node2-kaspad.service" ]; passed 'failed download creates no service'
new_case; echo 11 > "$CASE_ROOT/probes"; mkdir -p "$CASE_ROOT/var/lib/oracle-node2-kaspa"; echo preserve > "$CASE_ROOT/var/lib/oracle-node2-kaspa/sentinel"; run; [ "$RESULT" != 0 ]; no_mutation; [ "$(cat "$CASE_ROOT/var/lib/oracle-node2-kaspa/sentinel")" = preserve ]; passed 'foreign existing state is not adopted'
new_case; echo 11 > "$CASE_ROOT/probes"; echo 0 > "$CASE_ROOT/kaspa-static-uid"; run; [ "$RESULT" != 0 ]; no_mutation; grep -F 'must not use a root identity' "$CASE_ROOT/output" >/dev/null; passed 'pre-existing root Kaspa identity is rejected'
new_case; echo 11 > "$CASE_ROOT/probes"; echo 996 > "$CASE_ROOT/kaspa-static-uid"; run; [ "$RESULT" != 0 ]; no_mutation; grep -F 'must not share the Oracle user identity' "$CASE_ROOT/output" >/dev/null; passed 'pre-existing Kaspa UID alias of Oracle is rejected'
new_case; echo 11 > "$CASE_ROOT/probes"; mkdir -p "$CASE_ROOT/var/lib/private"; ln -s /missing "$CASE_ROOT/var/lib/private/oracle-node2-kaspa"; run; [ "$RESULT" != 0 ]; no_mutation; [ -L "$CASE_ROOT/var/lib/private/oracle-node2-kaspa" ]; passed 'dangling private state symlink is not adopted'
new_case; echo 11 > "$CASE_ROOT/probes"; echo /etc/systemd/system/oracle-node2-kaspad.service.d/override.conf > "$CASE_ROOT/dropins"; run; [ "$RESULT" != 0 ]; no_mutation; passed 'loaded systemd drop-ins prevent setup'
new_case; echo 11 > "$CASE_ROOT/probes"; mkdir -p "$CASE_ROOT/etc/systemd/system/oracle-node2-kaspad.service.d"; run; [ "$RESULT" != 0 ]; no_mutation; passed 'unloaded override directories prevent setup'
new_case; echo 11 > "$CASE_ROOT/probes"; echo /run/systemd/transient/oracle-node2-kaspad.service > "$CASE_ROOT/foreign-fragment"; run; [ "$RESULT" != 0 ]; no_mutation; passed 'foreign effective unit fragment prevents setup'
new_case; echo 11 > "$CASE_ROOT/probes"; : > "$CASE_ROOT/state-during-download"; run; [ "$RESULT" != 0 ]; reject_command 'systemctl (enable|daemon-reload)'; [ ! -e "$CASE_ROOT/etc/systemd/system/oracle-node2-kaspad.service" ]; passed 'foreign state created during download prevents service creation'
new_case; echo 11 > "$CASE_ROOT/probes"; printf '#!/bin/sh\nexit 0\n' > "$CASE_ROOT/mock-bin/kaspad"; chmod 755 "$CASE_ROOT/mock-bin/kaspad"; run; [ "$RESULT" != 0 ]; no_mutation; passed 'installed idle kaspad binary prevents a second installation'
new_case; echo 11 > "$CASE_ROOT/probes"; mkdir -p "$CASE_ROOT/usr/local/bin"; printf 'preserve\n' > "$CASE_ROOT/usr/local/bin/kaspad"; run; [ "$RESULT" != 0 ]; no_mutation; [ "$(cat "$CASE_ROOT/usr/local/bin/kaspad")" = preserve ]; passed 'manual installation outside execution PATH prevents a second installation'
new_case; chmod 777 "$CASE_ROOT/prefix/bin"; run; [ "$RESULT" != 0 ]; [ ! -s "$CASE_ROOT/commands" ]; passed 'root refuses an untrusted Oracle executable directory before execution'
new_case; mv "$CASE_ROOT/config.json" "$CASE_ROOT/config.real"; ln -s "$CASE_ROOT/config.real" "$CASE_ROOT/config.json"; run; [ "$RESULT" != 0 ]; [ ! -s "$CASE_ROOT/commands" ]; passed 'root rejects a symlink configuration before execution'
new_case; echo 11 > "$CASE_ROOT/probes"; mkdir -p "$CASE_ROOT/var/lib/bin"; cp "$CASE_ROOT/prefix/bin/oracle-node" "$CASE_ROOT/var/lib/bin/oracle-node"
RESULT=0; sh "$PROJECT/tools/setup-kaspa.sh" "$CASE_ROOT/var/lib" "$CASE_ROOT/config.json" > "$CASE_ROOT/output" 2>&1 || RESULT=$?
[ "$RESULT" != 0 ]; no_mutation; grep -F 'state must be outside the Oracle software prefix' "$CASE_ROOT/output" >/dev/null; passed 'software prefix cannot contain managed Kaspa state'
new_case; echo 11 > "$CASE_ROOT/probes"; mkdir -p "$CASE_ROOT/var/lib/oracle-node2-kaspa/oracle/bin"; cp "$CASE_ROOT/prefix/bin/oracle-node" "$CASE_ROOT/var/lib/oracle-node2-kaspa/oracle/bin/oracle-node"
RESULT=0; sh "$PROJECT/tools/setup-kaspa.sh" "$CASE_ROOT/var/lib/oracle-node2-kaspa/oracle" "$CASE_ROOT/config.json" > "$CASE_ROOT/output" 2>&1 || RESULT=$?
[ "$RESULT" != 0 ]; no_mutation; grep -F 'software must not be installed inside managed Kaspa state' "$CASE_ROOT/output" >/dev/null; passed 'software prefix cannot be inside managed Kaspa state'
new_case; echo 11 > "$CASE_ROOT/probes"; mkdir -p "$CASE_ROOT/var/lib/oracle-node2-kaspa"; cp "$CASE_ROOT/config.json" "$CASE_ROOT/var/lib/oracle-node2-kaspa/config.json"
RESULT=0; sh "$PROJECT/tools/setup-kaspa.sh" "$CASE_ROOT/prefix" "$CASE_ROOT/var/lib/oracle-node2-kaspa/config.json" > "$CASE_ROOT/output" 2>&1 || RESULT=$?
[ "$RESULT" != 0 ]; no_mutation; grep -F 'configuration must be outside managed Kaspa state' "$CASE_ROOT/output" >/dev/null; passed 'Oracle configuration cannot be inside managed Kaspa state'
new_case; unset ORACLE_SETUP_KASPA_TEST_MODE; run; [ "$RESULT" != 0 ]; [ ! -s "$CASE_ROOT/commands" ]; passed 'test injection requires both explicit settings'
printf 'Kaspa setup checks passed: %s\n' "$COUNT"
