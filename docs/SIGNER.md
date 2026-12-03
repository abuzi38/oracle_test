# Wallet backup and recovery

The managed worker holds only the public wallet descriptor. A separate local
signer holds an encrypted private key and its own durable journal. Root runs
financial commands; the worker account can request only permitted job operations.

`--wallet-init` requires an interactive foreground terminal. It displays the
private key once and requires `BACKUP CONFIRMED`. Save it offline immediately.
An interrupted setup retains the encrypted key; it does not generate another
wallet or repeat a completed display. Normal starts and updates need no password.

Stop the worker and signer before a filesystem backup. Preserve:

- `/etc/oracle-node2`: worker/signer configuration, public identity, provisioning
  state and readiness marker.
- `/var/lib/oracle-node2`: public wallet descriptor and complete worker journal.
- `/var/lib/oracle-node2-signer`: complete signer journal.
- `/var/lib/oracle-node2-credentials`: encrypted credential and provisioning files.
- `/var/lib/systemd/credential.secret` and `/etc/machine-id`: matching host key and
  machine identity used to encrypt the credential.

Keep SQLite WAL/SHM files, ownership and permissions. A credential without its
matching host key and machine-id is insufficient. The complete credential recovery
set permits decryption and must remain private. A private key alone cannot restore
pending reservations, frozen answers or signature history from missing journals.
Test backups in isolation without broadcasting before retiring old copies.

Docker stores its host key and machine-id in the persistent credential volume.
Retain all named volumes in `docker/compose.yaml`, the same project name and the
same UID/GIDs. Never place private recovery files in an image, release or GitHub.

For a reviewed migration of an existing plaintext wallet, stop both writers and
back up first, then use the installed root-only helper:

```sh
sudo /opt/oracle-node2/libexec/oracle-wallet-provision --config /etc/oracle-node2/signer.json migrate
```

This preserves the wallet identity and moves no funds. Existing managed encrypted
wallets do not need migration or another initialization. Follow [UPGRADE.md](UPGRADE.md).
