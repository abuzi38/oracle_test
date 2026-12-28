# Orakel Final 2.0

This release runs the Oracle job Indexer, isolated wallet Signer, and Main worker
as three versioned Docker services on Linux x86-64. The host needs systemd,
Docker Compose, OpenSSL, and a synchronized local Kaspa mainnet node.

Obtain `bin/orakel-final` and the Ed25519 release public key from a trusted
source independently of the archive. Run as root:

```sh
./bin/orakel-final install --release /path/to/orakel-final-2.0-v2.0.20-linux-x86_64.tar.gz --public-key /path/to/trusted-release.pub
./bin/orakel-final status
```

On the existing Oracle server, use `adopt` with the same release and public-key
arguments. It preserves the wallet identity, Indexer state, and Main journal.
If an encrypted wallet credential is already available on this host, setup
adopts it. On a new host, supply the existing key through the protected
`--wallet-import-fd` option. Only when no wallet exists or is supplied does
setup generate a new wallet and display its recovery key once.

Main starts after an accepted, wallet-matched StakeV5 descriptor is activated:

```sh
./bin/orakel-final activate --descriptor /root/accepted-stake-v5.json
./bin/orakel-final status
```

Main defaults to 1 KAS per accepted answer. To change the
[minimum reward](docs/OPERATIONS.md#set-a-minimum-reward-for-new-jobs)
after active jobs finish, run

```sh
./bin/orakel-final set-min-reward --kas 1.25
systemctl restart orakel-final-main.service
./bin/orakel-final status
```

Updates are explicit and preserve all durable state:

```sh
./bin/orakel-final update --release /path/to/new-release.tar.gz
./bin/orakel-final status
```

See [operations](docs/OPERATIONS.md) for wallet import, stake, adoption,
rollback, and recovery procedures. See [release build](docs/RELEASE.md) for
packaging and signature checks.
