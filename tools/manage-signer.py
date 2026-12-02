#!/usr/bin/python3
"""Root-only managed local-wallet provisioning. Never logs private material."""
import argparse
import ctypes
import fcntl
import json
import os
import pathlib
import resource
import stat
import subprocess
import sys
import tempfile


def require(condition, message):
    if not condition:
        raise ValueError(message)


def read_private(path, owner=0, maximum=16384):
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW)
    with os.fdopen(fd, 'rb') as stream:
        info = os.fstat(stream.fileno())
        require(stat.S_ISREG(info.st_mode) and info.st_uid == owner and not info.st_mode & 0o077 and info.st_size <= maximum, 'Unsafe private file')
        data = stream.read(maximum + 1)
    require(len(data) <= maximum, 'Private file exceeds limit')
    return data


def root_path(path, leaf=True):
    path = pathlib.Path(path)
    require(path.is_absolute() and '..' not in path.parts, 'Absolute canonical managed path required')
    for item in [path, *path.parents] if leaf else list(path.parents):
        if item == pathlib.Path('/tmp'):
            # Isolated fixtures are allowed only below a private root-owned directory.
            require(str(path).startswith('/tmp/oracle-system-install-test.'), 'Temporary managed path rejected')
            continue
        if item.exists() or item.is_symlink():
            info = item.lstat()
            require(not stat.S_ISLNK(info.st_mode) and info.st_uid == 0 and not info.st_mode & 0o022, 'Managed paths require root ownership and no untrusted writers')
    return path


def atomic(path, data, mode=0o600, owner=0, group=0):
    path = pathlib.Path(path)
    require(not path.is_symlink(), 'Symlink output rejected')
    fd, temporary = tempfile.mkstemp(prefix='.' + path.name + '.', dir=path.parent)
    try:
        os.fchmod(fd, mode)
        os.fchown(fd, owner, group)
        with os.fdopen(fd, 'wb') as stream:
            stream.write(data)
            stream.flush()
            os.fsync(stream.fileno())
        os.replace(temporary, path)
        directory = os.open(path.parent, os.O_RDONLY | os.O_DIRECTORY)
        try:
            os.fsync(directory)
        finally:
            os.close(directory)
    finally:
        if os.path.exists(temporary):
            os.unlink(temporary)


def encoded(value):
    return (json.dumps(value, sort_keys=True, separators=(',', ':')) + '\n').encode()


def run(argv, data=None):
    result = subprocess.run(argv, input=data, stdout=subprocess.PIPE, stderr=subprocess.PIPE, check=False, env={'PATH':'/usr/sbin:/usr/bin:/sbin:/bin'})
    require(result.returncode == 0, 'Managed credential operation failed; no wallet was replaced')
    return result.stdout



UPGRADE_HELP = (
    'Update blocked: incompatible configuration or journal storage. '
    'Existing executables, wallet keys, encrypted credentials and complete journals must remain intact. '
    'Restore the matching configuration and journal set, then review the installation before updating. '
    'Current V5 journals retain their existing attested-v4.sqlite3 and signer-attested-v4.sqlite3 filenames. '
    'Never create a fresh database or reset reservations to bypass this check. '
    'This check never replaces a wallet, rewrites a database or moves funds.'
)


def check_update(config_path):
    """Read public configuration and immutable SQLite metadata before any update."""
    import sqlite3
    path = pathlib.Path(config_path)
    for component in [path, *path.parents]:
        require(not component.is_symlink(), 'Symlink configuration path rejected')
    if not path.exists():
        known_state = path.parent / 'state'
        retained = [path.parent / 'signer.json']
        if path.parent.parent.name == 'etc' and path.parent.name == 'oracle-node2':
            known_state = path.parent.parent.parent / 'var/lib/oracle-node2'
        retained.extend(known_state / name for name in ['wallet.json','jobs.sqlite3','attested-v4.sqlite3','credentials.json'])
        require(not any(item.exists() or item.is_symlink() for item in retained), 'Existing wallet/journal without its configuration; restore the original configuration before update. '+UPGRADE_HELP)
        return
    require(path.is_file() and path.stat().st_size <= 65536, 'Invalid existing configuration')
    worker = json.loads(path.read_bytes())
    require(isinstance(worker, dict) and 'registration' not in worker, UPGRADE_HELP)
    registration = worker.get('governance_registration')
    require(registration is None or isinstance(registration, dict) and type(registration.get('protocol')) is int and registration.get('protocol') == 5, 'Active stake configuration is unsupported: only V5 stake is supported. Existing wallet, keys and journals were left unchanged.')
    name = worker.get('database')
    require(isinstance(name, str) and name, UPGRADE_HELP)
    database = pathlib.Path(name)
    if not database.is_absolute():
        database = path.parent / database

    def database_profile(database, expected, default_name):
        for component in [database, *database.parents]:
            require(not component.is_symlink(), 'Symlink journal path rejected')
        if not database.exists():
            require(database.name == default_name, UPGRADE_HELP)
            return
        require(database.is_file(), 'Invalid existing journal')
        if database.stat().st_size == 0:
            require(database.name == default_name, UPGRADE_HELP)
            return
        try:
            with sqlite3.connect(database.absolute().as_uri()+'?mode=ro&immutable=1', uri=True) as db:
                application = db.execute('PRAGMA application_id').fetchone()[0]
                populated = db.execute("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%')").fetchone()[0]
        except sqlite3.Error:
            raise ValueError(UPGRADE_HELP) from None
        wal = pathlib.Path(str(database)+'-wal')
        require(application == expected or application == 0 and not populated and not (wal.exists() and wal.stat().st_size > 0) and database.name == default_name, UPGRADE_HELP)

    database_profile(database, 0x4f524134, 'attested-v4.sqlite3')
    old_worker = database.parent / 'jobs.sqlite3'
    require(old_worker == database or not old_worker.exists(), UPGRADE_HELP)
    policy_path = path.parent / 'signer.json'
    require(not policy_path.is_symlink(), 'Symlink signer policy rejected')
    if policy_path.exists():
        require(policy_path.is_file() and policy_path.stat().st_size <= 16384, 'Invalid signer policy')
        policy = json.loads(policy_path.read_bytes())
        require(isinstance(policy, dict) and isinstance(policy.get('journal_path'), str), UPGRADE_HELP)
        journal = pathlib.Path(policy['journal_path'])
        require(journal.is_absolute() and journal.name == 'signer-attested-v4.sqlite3', UPGRADE_HELP)
        database_profile(journal, 0x4f535134, 'signer-attested-v4.sqlite3')
        require(not (journal.parent/'signer.sqlite3').exists(), UPGRADE_HELP)
        for component in [journal, *journal.parents]:
            require(not component.is_symlink(), 'Symlink signer journal rejected')


def execute():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--config', required=True)
    parser.add_argument('command', choices=['provision', 'init', 'migrate'])
    args = parser.parse_args()
    require(os.geteuid() == 0, 'Managed wallet provisioning requires root')
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
    libc = ctypes.CDLL(None, use_errno=True)
    require(libc.prctl(4, 0, 0, 0, 0) == 0, 'Cannot disable wallet provisioner dumpability')
    policy_path = root_path(args.config)
    require(policy_path.name == 'signer.json', 'Managed signer configuration required')
    policy_stat = policy_path.stat()
    require(stat.S_ISREG(policy_stat.st_mode) and policy_stat.st_size <= 16384, 'Invalid signer configuration')
    policy = json.loads(policy_path.read_bytes())
    parent = policy_path.parent
    worker_config_path = root_path(parent / 'config.json')
    require(worker_config_path.is_file() and worker_config_path.stat().st_size <= 65536, 'Invalid worker configuration')
    check_update(worker_config_path)
    worker = json.loads(worker_config_path.read_bytes())
    worker_wallet = pathlib.Path(worker['wallet'])
    require(worker_wallet.is_absolute() and worker_wallet.name == 'wallet.json', 'Managed worker wallet path required')
    worker_state = worker_wallet.parent
    info = worker_state.lstat()
    require(stat.S_ISDIR(info.st_mode) and info.st_uid == policy['worker_uid'] and stat.S_IMODE(info.st_mode) == 0o700, 'Unsafe worker state ownership')
    require(not worker_state.is_symlink(), 'Symlink worker state rejected')
    worker_group = info.st_gid
    public_wallet = root_path(policy['public_wallet_path'], leaf=False)
    require(public_wallet.parent == parent and public_wallet.name == 'wallet-public.json', 'Public wallet path must be in managed configuration directory')
    prefix = pathlib.Path(policy['compiler']).parent.parent
    signer = root_path(prefix / 'bin/oracle-signer')
    require(signer.is_file() and os.access(signer, os.X_OK), 'Installed signer executable missing')
    signer_state = pathlib.Path(policy['journal_path']).parent
    root_path(signer_state, leaf=False)
    signer_state_info = signer_state.lstat()
    require(stat.S_ISDIR(signer_state_info.st_mode) and not signer_state.is_symlink() and stat.S_IMODE(signer_state_info.st_mode) == 0o700 and signer_state_info.st_uid != policy['worker_uid'] and signer_state_info.st_uid != 0, 'Unsafe signer state')
    credentials = parent.parent.parent / 'var/lib/oracle-node2-credentials' if str(parent).startswith('/tmp/oracle-system-install-test.') else pathlib.Path('/var/lib/oracle-node2-credentials')
    credentials = root_path(credentials)
    require(credentials.is_dir() and stat.S_IMODE(credentials.stat().st_mode) == 0o700, 'Private credential directory missing')
    credential = credentials / 'oracle-wallet.credential'
    state_file = credentials / 'wallet-provision.json'
    lock_fd = os.open(credentials / '.provision.lock', os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW, 0o600)
    lock_meta = os.fstat(lock_fd)
    require(lock_meta.st_uid == 0 and stat.S_ISREG(lock_meta.st_mode) and not lock_meta.st_mode & 0o077, 'Unsafe provision lock')
    fcntl.flock(lock_fd, fcntl.LOCK_EX)
    # systemd's host secret is bound to machine-id. Check before any operation:
    # systemd-creds may otherwise discard a secret from a different machine.
    current_machine_id = pathlib.Path('/etc/machine-id').read_bytes().strip()
    require(len(current_machine_id) == 32 and all(c in b'0123456789abcdef' for c in current_machine_id), 'Valid systemd machine identity required')
    saved_machine_id = credentials / 'machine-id'
    if saved_machine_id.exists():
        root_path(saved_machine_id)
        require(saved_machine_id.read_bytes().strip() == current_machine_id, 'Machine identity differs; restore the original machine-id before accessing credentials')
    else:
        require(not credential.exists() and not state_file.exists(), 'Original machine identity missing for existing wallet; restore it')
        atomic(saved_machine_id, current_machine_id + b'\n', mode=0o444)
    host_key = pathlib.Path('/var/lib/systemd/credential.secret')
    if not host_key.exists():
        require(not credential.exists() and not state_file.exists(), 'Host credential key missing for existing wallet; restore matching host key')
        run(['/usr/bin/systemd-creds', 'setup'])
    require(stat.S_IMODE(host_key.stat().st_mode) == 0o400, 'systemd host key must have mode0400')
    read_private(host_key, maximum=8192)
    if args.command == 'provision':
        print('Local signer prepared; no wallet created.')
        return
    tty = None
    existing = json.loads(read_private(state_file)) if state_file.exists() else None
    if existing is not None and existing['phase'] == 'confirmed':
        require(credential.is_file() and public_wallet.is_file() and worker_wallet.is_file(), 'Confirmed wallet files missing; restore existing wallet rather than generating one')
        read_private(credential, maximum=16384)
        plaintext = run(['/usr/bin/systemd-creds', 'decrypt', '--name=oracle-wallet', str(credential), '-'])
        identity = json.loads(run([str(signer), '--wallet-identity-stdin'], plaintext))
        descriptor = {**identity, 'signer_socket':policy['socket_path']}
        require(descriptor == existing['descriptor'], 'Confirmed encrypted wallet identity mismatch')
        require(json.loads(read_private(worker_wallet, owner=policy['worker_uid'], maximum=4096)) == descriptor, 'Worker public wallet differs from encrypted wallet')
        root_path(public_wallet)
        require(public_wallet.stat().st_size <= 4096 and json.loads(public_wallet.read_bytes()) == descriptor, 'Signer public wallet differs from encrypted wallet')
        ready = parent / 'wallet-ready'
        if ready.exists():
            root_path(ready)
            require(ready.read_bytes() == b'confirmed\n', 'Invalid wallet readiness marker')
        else:
            atomic(ready, b'confirmed\n', mode=0o640, owner=0, group=worker_group)
        print('Wallet is already initialized. The private key is not displayed again.')
        return
    if args.command == 'init':
        tty_fd = os.open('/dev/tty', os.O_RDWR | os.O_NOCTTY)
        require(os.isatty(tty_fd) and os.tcgetpgrp(tty_fd) == os.getpgrp(), 'A foreground terminal is required for the one-time wallet backup')
        tty_read = os.fdopen(os.dup(tty_fd), 'r', encoding='utf-8')
        tty = os.fdopen(tty_fd, 'w', encoding='utf-8', buffering=1)
    if existing is None:
        require(not credential.exists() and not public_wallet.exists(), 'Existing signer wallet requires recovery; no new key generated')
        if args.command == 'init':
            require(not worker_wallet.exists() and not worker_wallet.is_symlink(), 'A wallet already exists; use explicit migration')
            private = {'network':'kaspa-mainnet', 'private_key':os.urandom(32).hex()}
            plaintext = encoded(private)
            phase = 'prepared'
        else:
            plaintext = read_private(worker_wallet, owner=policy['worker_uid'], maximum=4096)
            phase = 'migrating'
        identity = json.loads(run([str(signer), '--wallet-identity-stdin'], plaintext))
        require(identity.get('network') == 'kaspa-mainnet' and isinstance(identity.get('node_key'), str) and len(identity['node_key']) == 64 and isinstance(identity.get('address'), str), 'Invalid wallet identity')
        descriptor = {**identity, 'signer_socket':policy['socket_path']}
        encrypted = run(['/usr/bin/systemd-creds', 'encrypt', '--with-key=host', '--name=oracle-wallet', '-', '-'], plaintext)
        require(run(['/usr/bin/systemd-creds', 'decrypt', '--name=oracle-wallet', '-', '-'], encrypted) == plaintext, 'Encrypted wallet verification failed')
        # Persist an intent first; recovery can safely identify an interrupted encryption commit.
        existing = {'phase':phase, 'descriptor':descriptor}
        atomic(state_file, encoded(existing))
        atomic(credential, encrypted)
    else:
        if not credential.exists():
            require(existing['phase'] == 'migrating' and args.command == 'migrate', 'Interrupted wallet encryption requires recovery; never generate a replacement key')
            original = read_private(worker_wallet, owner=policy['worker_uid'], maximum=4096)
            original_identity = json.loads(run([str(signer), '--wallet-identity-stdin'], original))
            require({**original_identity, 'signer_socket':policy['socket_path']} == existing['descriptor'], 'Interrupted migration identity mismatch')
            encrypted = run(['/usr/bin/systemd-creds', 'encrypt', '--with-key=host', '--name=oracle-wallet', '-', '-'], original)
            require(run(['/usr/bin/systemd-creds', 'decrypt', '--name=oracle-wallet', '-', '-'], encrypted) == original, 'Encrypted migration verification failed')
            atomic(credential, encrypted)
        read_private(credential, maximum=16384)
        plaintext = run(['/usr/bin/systemd-creds', 'decrypt', '--name=oracle-wallet', str(credential), '-'])
        identity = json.loads(run([str(signer), '--wallet-identity-stdin'], plaintext))
        require(identity['node_key'] == existing['descriptor']['node_key'], 'Wallet recovery identity mismatch')
        require((args.command == 'migrate') == (existing['phase'] == 'migrating'), 'Finish the existing wallet operation before starting another')
    descriptor_bytes = encoded(existing['descriptor'])
    atomic(public_wallet, descriptor_bytes, mode=0o640, owner=0, group=worker_group)
    if args.command == 'init':
        if existing['phase'] == 'prepared':
            private = json.loads(plaintext)
            existing['phase'] = 'displayed'
            atomic(state_file, encoded(existing))
            tty.write('\nPRIVATE WALLET BACKUP — shown once only. Keep this offline.\n' + private['private_key'] + '\n\n')
            tty.flush()
        else:
            tty.write('The private key has already been displayed; it will not be shown again.\n')
        tty.write('Type BACKUP CONFIRMED after saving the private key offline: ')
        tty.flush()
        require(tty_read.readline().strip() == 'BACKUP CONFIRMED', 'Backup not confirmed; encrypted wallet retained, no replacement generated')
        tty.close()
        tty_read.close()
    atomic(worker_wallet, descriptor_bytes, mode=0o600, owner=policy['worker_uid'], group=worker_group)
    existing['phase'] = 'confirmed'
    atomic(state_file, encoded(existing))
    atomic(parent / 'wallet-ready', b'confirmed\n', mode=0o640, owner=0, group=worker_group)
    print('Wallet initialized. Public identity: ' + existing['descriptor']['node_key'])
    print('Address: ' + existing['descriptor']['address'])
    print('Enable the local signer and Oracle services after reviewing configuration.')


if __name__ == '__main__':
    try:
        if len(sys.argv) == 3 and sys.argv[1] == '--check-update':
            check_update(sys.argv[2])
        else:
            execute()
    except (ValueError, KeyError, OSError, json.JSONDecodeError) as error:
        # Never include subprocess input, private payloads or arbitrary file contents.
        print('Wallet provisioning failed: ' + str(error), file=sys.stderr)
        sys.exit(1)
