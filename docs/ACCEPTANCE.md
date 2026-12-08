# Release acceptance

Run these checks against the exact release archive intended for installation.
Run the release checks against the archive that will be installed. The
disposable installation and update checks are performed in the private
validation environment before publication.

## Automated gates

```sh
python3 release/verify-release.py --archive /path/to/orakel-final-2.0-v2.0.1-linux-x86_64.tar.gz --public-key /path/to/trusted-release-key.pem
python3 release/audit_release.py --archive /path/to/orakel-final-2.0-v2.0.1-linux-x86_64.tar.gz
```

The release verifier checks the manifest, exact member set, hashes, detached
signature, platform, schemas, and immutable image references. The independent
audit rejects credentials, wallet files, SQLite databases and journals, logs,
and build output even when those files were included in the manifest.
`--allow-unsigned` is for disposable fixture archives only. Do not use it to
install or publish a production release.

## Installation and update scenarios

The disposable installer tests must prove that a broken archive is rejected
before it creates or changes a deployment; an installation preserves an
existing encrypted wallet; and an update leaves the Indexer SQLite database,
Main financial journal, and credential byte-for-byte intact. In particular,
the Main journal may contain a `send_started` intent whose network outcome is
still being reconciled. A deployment restart must not submit that intent again.

For a live acceptance test, record the wallet public key, the Indexer cursor,
the Main journal status, the installed release version, and the three service
states before and after the operation. Confirm that the wallet key and
StakeV5 descriptor are unchanged, the Indexer continues from its stored DAG
cursor, and Main reconciles existing intents without a duplicate broadcast.
Perform a funded job test only under a separate explicit authorization.

## Release boundary

Keep writable configuration, databases (including SQLite WAL and SHM files),
encrypted credentials, and logs outside the versioned release directory and
Docker images. Preserve these files across updates and same-schema rollback.
Do not restore an older financial journal over a newer one. A schema-changing
release needs a separate migration and rollback procedure before publication.
