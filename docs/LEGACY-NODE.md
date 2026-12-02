# Oracle Node

**3.0.0-preview.1 · Rust · Linux x86_64 · MIT**

Oracle Node discovers accepted Kaspa jobs, runs their scheduled API requests and
publishes signed, stake-attested answer covenants. It uses native Rust RPC, HTTP, SQLite and wallet
implementations. The supported deployment is the pinned Soluni504E profile on
`kaspa-mainnet`.

A job can select one field from each of up to three JSON APIs using GET or POST.
The selected JSON token is preserved exactly, including trailing zeros, large
numbers, strings and exponent notation. Each source keeps its own answer. The
node does not round or combine these values. Each new job requests one query time.
Every accepted answer carries an authenticated proof of its node-owned stake,
exact amount and original native deposit DAA.

## Install

From an extracted Linux executable archive:

```sh
sudo sh install.sh
```

For a source checkout, first build with Rust **1.94.0**, a C/C++ build toolchain
and `protoc`, then stage that executable for installation:

```sh
cargo build --locked --release
sh tools/verify-compiler.sh
install -m 755 target/release/oracle-node bin/oracle-node
install -m 755 target/release/oracle-signer bin/oracle-signer
sudo sh install.sh
```

The default installation requires root and keeps software, configuration and
runtime data separate. It requires Linux, `python3`, standard user-management
tools and systemd for service setup:

| Purpose | Path | Owner |
| --- | --- | --- |
| Executable and compiler | `/opt/oracle-node2/bin/` | root |
| Configuration | `/etc/oracle-node2/config.json` | root, readable by `oracle-node2` |
| Public wallet descriptor, SQLite journal and locks | `/var/lib/oracle-node2/` | `oracle-node2` |
| Encrypted wallet and provisioning metadata | `/var/lib/oracle-node2-credentials/` | root only |
| Signer journal | `/var/lib/oracle-node2-signer/` | `oracle-signer2` |
| Managed Kaspa data | `/var/lib/oracle-node2-kaspa/` | separate Kaspa service identity |

The installer creates configuration only when absent. Existing configuration,
wallets and journals are preserved. It installs the Oracle service definition
without enabling or starting it. It also prepares a separate local signer.
It never initializes a wallet or spends funds. See [wallet security](docs/SIGNER.md).

Setup checks the configured Kaspa RPC through the Rust client. It reuses a ready
Mainnet node with UTXO indexing and waits if that node is synchronizing. There is
no fixed synchronization time. If the default `127.0.0.1:16110` endpoint is
unreachable and no existing Kaspa process, service or conflicting listener is
found, setup can install the official Kaspa **2.1.0** release. Its separate service
is `oracle-node2-kaspad.service`, with executable
`/opt/oracle-node2-kaspa/bin/kaspad`. Third-party services and data are not adopted;
an unreachable custom endpoint remains an error. Automatic Kaspa setup requires
Linux x86_64, systemd, network access and `unzip`.

For offline installation or an update without RPC or service changes:

```sh
sudo sh install.sh --software-only
```

A fresh system installation still creates its service account, configuration and
state directory in this mode. An existing service definition is left unchanged.
To use a custom endpoint, first use this mode, set `rpc_server` in
`/etc/oracle-node2/config.json`, then run the installer without `--software-only`.

An explicit `--prefix` selects the portable layout, including for existing
installations:

```sh
sh install.sh --prefix /absolute/path/oracle-node --software-only
```

Portable configuration and state remain at `PREFIX/config.json` and
`PREFIX/state/`; the installer does not move them into the system paths. See
[build and release checks](docs/BUILD.md) and [upgrade instructions](docs/UPGRADE.md).

## Docker

From the extracted Linux executable archive:

```sh
docker compose -f docker/compose.yaml up -d --build
```

Compose keeps Oracle state, signer state, encrypted credentials, configuration,
backups, Kaspa data/code and service configuration in named volumes. Container replacement retains them. Back up the
volumes separately; `docker compose down -v` deletes them. No RPC ports are
published to the host.

On a fresh installation, check Kaspa readiness, then initialize a wallet
explicitly only if this is a new operator:

```sh
docker compose -f docker/compose.yaml exec oracle runuser -u oracle-node2 -- /opt/oracle-node2/bin/oracle-node --config /etc/oracle-node2/config.json --doctor
docker compose -f docker/compose.yaml exec -it oracle /opt/oracle-node2/bin/oracle-node --config /etc/oracle-node2/config.json --wallet-init
```

Inspect and fund that wallet, configure the job/stake settings, then start Oracle:

```sh
docker compose -f docker/compose.yaml exec oracle systemctl enable --now oracle-node2-signer.service oracle-node2.service
```

Existing enabled operators resume after the configured Kaspa endpoint is ready.
The image never creates a replacement wallet or resets a journal. Existing
container-layer installations require a separate stopped-writer migration into
the volumes; this Compose file does not adopt their data automatically.

## Configure and inspect

System configuration contains absolute paths. Portable paths are relative to the
configuration file. Optional API credentials belong in
`/var/lib/oracle-node2/credentials.json`, owned by `oracle-node2` with mode `0600`;
set `credentials_file` to that absolute path. The managed wallet descriptor is
public-only. Retain the encrypted signer credential, its matching host key and machine-id, and complete
SQLite journals when moving an installation.

```sh
sudo -u oracle-node2 /opt/oracle-node2/bin/oracle-node --config /etc/oracle-node2/config.json --doctor
sudo -u oracle-node2 /opt/oracle-node2/bin/oracle-node --config /etc/oracle-node2/config.json --observe --ticks 5
sudo -u oracle-node2 /opt/oracle-node2/bin/oracle-node --config /etc/oracle-node2/config.json --status
```

Observation discovers and stores jobs without loading a wallet or submitting
transactions. Fresh state starts from a bounded recent chain prefix; historical
replay needs `start_block` and retained accepted transaction bodies.

## Run an operator

For a **new** wallet only:

```sh
sudo /opt/oracle-node2/bin/oracle-node --config /etc/oracle-node2/config.json --wallet-init
sudo systemctl enable --now oracle-node2-signer.service
sudo -u oracle-node2 /opt/oracle-node2/bin/oracle-node --config /etc/oracle-node2/config.json --wallet-info
sudo -u oracle-node2 /opt/oracle-node2/bin/oracle-node --config /etc/oracle-node2/config.json --wallet-balance
```

Existing operators preserve the same key and journal through explicit signer migration;
never initialize a replacement wallet.
Use the current canonical stake contract. Eligibility is checked
against the pinned scripts, token lineage, locked amount and current UTXOs.
After reviewing the configuration and funding the existing wallet, explicitly
start the system service:

```sh
sudo systemctl enable --now oracle-node2-signer.service oracle-node2.service
```

Portable operators use their own executable and configuration paths instead.

Normal operation can spend KAS and publish results. SIGINT/SIGTERM request bounded
shutdown; durable signed transactions and reservations survive restart. Run one
service per database, using the service template under `tools/`.

Stake deposit and withdrawal use direct commands with the existing wallet:

```sh
sudo /opt/oracle-node2/bin/oracle-node --config /etc/oracle-node2/config.json --stake-deposit 7000
sudo /opt/oracle-node2/bin/oracle-node --config /etc/oracle-node2/config.json --stake-withdraw
```

No request or prepared-transaction files are needed. Deposit selects up to three
verified SOLUNI504E outputs and owned KAS for carriers and the fee. Withdrawal
returns the current stake to the same wallet; it needs separate KAS fee funding.
The running node reads the new stake from its durable journal without a config
file edit. Answers may publish before maturity; payment requires the original
deposit DAA plus 864,000 steps. Each answer has a separately funded, refundable
0.5 KAS receipt carrier.
Each invocation sends at most once. `accepted` means the RPC accepted the transaction,
not that the chain confirmed it. A rejected or unknown result returns a nonzero
exit status; explicit operator sends are never retried in the background.

A manually repeated deposit reuses the existing pending stake and its exact inputs.
An increased fee reduces only the same owner's final KAS change. Signed attempts
and reservations remain archived so a delayed old transaction cannot produce a
second independent deposit. Never delete the database or clear reservations by hand.

Advanced operator transactions still support `--prepare-request FILE` and
`--submit-prepared FILE`. Submission requires the exact locally stored transaction,
valid input proofs, VM/mass checks and the configured fee ceiling. Prepared requests
never broadcast automatically.

## Wallet balances

`--wallet-balance` reads KAS from the configured Kaspa node and obtains a SOLUNI
snapshot from Kasvio, with Kascov as fallback. Every listed token output is
verified against the local node using the pinned token program and owner key.
`soluni504e_atomic` reports available unlocked tokens after active reservations;
the snapshot total and reserved amount are reported separately. Locked pledges
are outside this free-token balance.

Check `token_balance_available` and `token_balance_source`. When neither source
can be verified, the token amount is `null`; `known_soluni504e_atomic` retains the
locally observed amount. `token_index_complete` describes the accepted indexer
snapshot, while `token_history_complete` remains false: local UTXO checks prove
listed cells, not that the indexer listed every cell. Balance discovery uses
temporary candidates; automatic funding continues to use the local accepted
transaction journal.

## Inspect contracts

The executable exposes its exact embedded contract sources without configuration,
RPC access or wallet access:

```sh
bin/oracle-node --contracts
bin/oracle-node --contract-source governance-stake-argent
bin/oracle-node --contract-source governance-payment-argent
```

The registry also includes the job, client pledge and upstream token contract.
Read the [contract and wallet security review](docs/CONTRACT-SECURITY.md) for
invariants, source hashes, actual VM tests and remaining limits.

The [paid-job builder and node](docs/PAID-JOBS.md) add the separately funded
300 KAS pool and once-per-key payments. [Governance sources](docs/JOB-GOVERNANCE.md)
include Argent, generated SIL and local validator tests. Existing installations keep their explicit service configuration; the installer
does not migrate deployed contracts or relocate their wallet and journal automatically.

## Operation and development

- [Module responsibilities and execution flow](docs/ARCHITECTURE.md)
- [Operating budgets and safety limits](docs/LIMITS.md)
- [Build, tests and release packaging](docs/BUILD.md)
- [Executed release validation](docs/VALIDATION.md)

Test fixtures live in test-only modules or `tests/` and are absent from the release
executable. Job creation and the independent result indexer are separate software.
This update accepts only the stake-attested answer protocol and job profile 2.
Old contracts are not reinterpreted or accepted through compatibility fallbacks.
See [upgrade instructions](docs/UPGRADE.md) before moving an existing stake.

Own node code is MIT licensed. Required upstream notices and compiler corresponding
sources are retained under `third_party/` and `packages/compiler-sources/`.

The [accepted-chain discovery flow](docs/discovery.md) documents scan commits, reorganization recovery and failure diagnostics.
