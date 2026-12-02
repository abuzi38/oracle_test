#!/bin/sh
# PID 1 remains systemd. Bootstrap never initializes a wallet or signs anything.
set -eu
PATH=/usr/sbin:/usr/bin:/sbin:/bin
export PATH
umask 077
RESUME_MARKER=/etc/systemd/system/.oracle-node2-container-resume

bootstrap() {
    RESUME=$1
    ATTEMPTS=0
    while ! systemctl show-environment >/dev/null 2>&1; do
        ATTEMPTS=$((ATTEMPTS + 1))
        if [ "$ATTEMPTS" -ge 120 ]; then
            echo 'Oracle bootstrap: systemd did not become ready.' >&2
            return 1
        fi
        sleep 1
    done
    echo 'Oracle bootstrap: preparing the persistent installation and Kaspa RPC.'
    sh /opt/oracle-release/install.sh
    runuser -u oracle-node2 -- /opt/oracle-node2/bin/oracle-node \
        --config /etc/oracle-node2/config.json --doctor
    if [ "$RESUME" = 1 ]; then
        if [ ! -f /var/lib/oracle-node2/wallet.json ] || [ -L /var/lib/oracle-node2/wallet.json ]; then
            echo 'Oracle bootstrap: previously enabled worker remains stopped because its wallet is missing or unsafe.' >&2
            return 1
        fi
        systemctl enable --now oracle-node2-signer.service oracle-node2.service
        rm -f "$RESUME_MARKER"
        echo 'Oracle bootstrap: previously enabled worker resumed.'
    else
        echo 'Oracle bootstrap: RPC ready. Initialize the wallet once explicitly, then enable signer and worker.'
    fi
    : > /run/oracle-bootstrap.ready
}

if [ "${1:-}" = --bootstrap ]; then
    [ "$#" -eq 2 ] || exit 2
    bootstrap "$2"
    exit
fi
[ "$#" -eq 0 ] || { echo 'This image starts systemd without command arguments.' >&2; exit 2; }
[ "$(id -u)" = 0 ] || { echo 'The systemd container must start as root.' >&2; exit 1; }
[ "$(id -u oracle-node2)" = 996 ] && [ "$(id -g oracle-node2)" = 996 ] && [ "$(id -u oracle-signer2)" = 994 ] && [ "$(id -g oracle-signer2)" = 994 ] || {
    echo 'Persistent Oracle UID/GID996 and signer UID/GID994 must remain unchanged.' >&2
    exit 1
}
for DIRECTORY in /var/lib/oracle-node2 /var/lib/oracle-node2-signer /var/lib/oracle-node2-credentials /etc/oracle-node2 /var/lib/private \
                 /opt/oracle-node2-kaspa /etc/systemd/system /var/backups; do
    mountpoint -q "$DIRECTORY" || {
        echo "Missing persistent volume: $DIRECTORY; use docker/compose.yaml." >&2
        exit 1
    }
done

# Only this exact systemd credential key is persistent; no other systemd data is exposed.
CREDENTIALS=/var/lib/oracle-node2-credentials
HOST_KEY=$CREDENTIALS/credential.secret
MACHINE_ID=$CREDENTIALS/machine-id
[ ! -L "$CREDENTIALS" ] && [ "$(stat -c %u:%g:%a "$CREDENTIALS")" = 0:0:700 ] || {
    echo 'Unsafe signer credential directory.' >&2; exit 1;
}
[ ! -L "$MACHINE_ID" ] || { echo 'Symlink machine identity rejected.' >&2; exit 1; }
if [ ! -e "$MACHINE_ID" ]; then
    [ ! -e "$HOST_KEY" ] && [ ! -e "$CREDENTIALS/oracle-wallet.credential" ] && [ ! -e "$CREDENTIALS/wallet-provision.json" ] || {
        echo 'Original machine identity is missing; restore it. No credential operation was attempted.' >&2; exit 1;
    }
    python3 - "$MACHINE_ID" <<'MACHINEID'
import os,sys
fd=os.open(sys.argv[1],os.O_WRONLY|os.O_CREAT|os.O_EXCL|os.O_NOFOLLOW,0o444)
os.fchmod(fd,0o444)
with os.fdopen(fd,'w') as f:f.write(os.urandom(16).hex()+'\n');f.flush();os.fsync(f.fileno())
MACHINEID
fi
[ -f "$MACHINE_ID" ] && [ "$(stat -c %u:%g:%a "$MACHINE_ID")" = 0:0:444 ] && grep -Eq '^[0-9a-f]{32}$' "$MACHINE_ID" || {
    echo 'Unsafe machine identity.' >&2; exit 1;
}
[ ! -L /etc/machine-id ] || { echo 'Symlink machine identity target rejected.' >&2; exit 1; }
if [ ! -e /etc/machine-id ]; then (umask 022; set -C; : > /etc/machine-id); fi
mount --bind "$MACHINE_ID" /etc/machine-id
mount -o remount,bind,ro /etc/machine-id
install -d -m 755 /var/lib/dbus
if [ -L /var/lib/dbus/machine-id ]; then
    [ "$(readlink -f /var/lib/dbus/machine-id)" = /etc/machine-id ] || { echo 'Foreign dbus machine identity link.' >&2; exit 1; }
else
    if [ ! -e /var/lib/dbus/machine-id ]; then (umask 022; set -C; : > /var/lib/dbus/machine-id); fi
    mount --bind "$MACHINE_ID" /var/lib/dbus/machine-id
    mount -o remount,bind,ro /var/lib/dbus/machine-id
fi
[ ! -L "$HOST_KEY" ] || { echo 'Symlink host credential key rejected.' >&2; exit 1; }
install -d -m 755 /var/lib/systemd
[ ! -L /var/lib/systemd/credential.secret ] || { echo 'Symlink systemd credential key rejected.' >&2; exit 1; }
if [ ! -e "$HOST_KEY" ]; then
    [ ! -e "$CREDENTIALS/oracle-wallet.credential" ] && [ ! -e "$CREDENTIALS/wallet-provision.json" ] || {
        echo 'Matching host credential key is missing; restore it. No replacement was generated.' >&2; exit 1;
    }
    systemd-creds setup
    install -m 400 /var/lib/systemd/credential.secret "$HOST_KEY"
fi
[ -f "$HOST_KEY" ] && [ "$(stat -c %u:%g:%a "$HOST_KEY")" = 0:0:400 ] || {
    echo 'Unsafe host credential key.' >&2; exit 1;
}
if [ ! -e /var/lib/systemd/credential.secret ]; then
    (umask 077; set -C; : > /var/lib/systemd/credential.secret)
fi
mount --bind "$HOST_KEY" /var/lib/systemd/credential.secret
mount -o remount,bind,ro /var/lib/systemd/credential.secret

# Gate an explicitly enabled worker until bootstrap has checked RPC readiness.
# The previous enablement is retained in the child, so normal recreations resume it.
RESUME=0
if systemctl --root=/ is-enabled --quiet oracle-node2.service >/dev/null 2>&1; then
    RESUME=1
    [ ! -L "$RESUME_MARKER" ] || { echo 'Unsafe worker resume marker.' >&2; exit 1; }
    : > "$RESUME_MARKER"
    systemctl --root=/ disable oracle-node2.service
elif [ -f "$RESUME_MARKER" ] && [ ! -L "$RESUME_MARKER" ]; then
    RESUME=1
fi
"$0" --bootstrap "$RESUME" &
# systemd credential mounts must propagate into its service mount namespaces.
# /run is this container's private tmpfs, never a host /run bind.
mount --make-shared /run
mount -o remount,rw /sys/fs/cgroup
exec /sbin/init
