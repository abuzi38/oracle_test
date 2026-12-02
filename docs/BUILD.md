# Build and package

Oracle Node 4 (`4.0.0-preview.2`) targets Linux x86_64 with Rust 1.94.0.
The supplied executable package requires glibc 2.39 or newer. A source build
requires a C/C++ compiler, standard Linux build tools and `protoc` on `PATH`.
SQLite is bundled; HTTPS uses Rustls. See
[FIFTY-VALIDATION.md](FIFTY-VALIDATION.md) for the executed Node 4 checks.

Run from the repository root:

```sh
rustup toolchain install 1.94.0 --profile minimal --component rustfmt --component clippy
cargo +1.94.0 fmt --package oracle-node --check
sh tools/verify-compiler.sh
cargo +1.94.0 clippy --locked --all-targets --no-deps -- -D warnings
cargo +1.94.0 test --locked --no-fail-fast
cargo +1.94.0 build --locked --release --bins
sh tools/package.sh /absolute/path/releases
sh tools/check-package.sh /absolute/path/releases
```

Initial dependency downloads require network access. `--offline` works when the pinned Cargo registry and Git dependencies are cached. The package is not a fully vendored offline Cargo distribution.

`Cargo.lock` pins dependencies. Local Argent crates are in `vendor/` with their original notices. Kaspa uses revision `a41a333b08848f41bf737b72592e463a6011b8ac`; SilverScript ABI uses `3ed973335b59269293564805cc2c58a14595ec03`.

The bundled `bin/silverc` has SHA-256 `10b8f3d5515f334bd4531485b4f2397a352313f54cc750a8194597918d7d2467`. Node compilation rejects a different compiler. Its corresponding sources, dependency sources, notices and rebuild instructions are in `packages/compiler-sources/`; byte-identical reproduction of the historical executable is not claimed.

`tools/package.sh` creates source and Linux executable archives plus `SHA256SUMS` from explicit inputs. Set `SOURCE_DATE_EPOCH` to normalize archive timestamps. Wallets, credentials, databases, logs and build caches are excluded. `tools/check-package.sh` verifies archives, embedded contracts, compiler identity, installation and preservation of existing configuration/state on reinstall. Both archives include `config.observer.example.json` for a separate [public observer](FIFTY-OBSERVER.md).

For a source installation, stage the executable you built as the regular user;
the installer then does not need a Rust toolchain under root:

```sh
install -m 755 target/release/oracle-node bin/oracle-node
install -m 755 target/release/oracle-signer bin/oracle-signer
```

For a system installation after that step, or from an extracted executable package:

```sh
sudo sh install.sh
```

Without `--prefix`, root is required. Code goes to `/opt/oracle-node2`, configuration
to `/etc/oracle-node2/config.json`, and wallet/journal state to
`/var/lib/oracle-node2`, owned by the dedicated `oracle-node2` account. The
configuration uses absolute paths; `config.example.json` remains a relative-path
example for portable installations. Optional credentials must be owned by the
Oracle account with mode `0600`, for example
`/var/lib/oracle-node2/credentials.json`.

System installation also requires `python3` for configuration validation and the
standard `useradd`/`groupadd` tools. Service setup requires systemd; the executable
package does not need Rust or Cargo installed.

The system installer prepares an Oracle unit without enabling or starting it.
Setup checks the configured Kaspa endpoint through the Rust client, reuses a
synchronized Mainnet node with UTXO indexing, and waits for a synchronizing node.
Existing Kaspa service configuration and data are not modified.

Only when the default `127.0.0.1:16110` endpoint is unreachable and no existing
Kaspa process, service or conflicting listener exists may setup install the
verified official Kaspa 2.1.0 Linux x86_64 release. This requires root, systemd,
network access and `unzip`. Its service is `oracle-node2-kaspad.service`; code is
under `/opt/oracle-node2-kaspa/bin/` and separate data under
`/var/lib/oracle-node2-kaspa/`. Its service identity cannot read the Oracle wallet
or journal. Setup does not adopt unrelated installations or substitute a local
node for an unreachable custom endpoint.

For an update without RPC or service changes:

```sh
sudo sh install.sh --software-only
```

A fresh system installation may provision its account, configuration and state
in this mode; unit installation, daemon reload, service start and RPC checks are
skipped. Existing configuration and state are never overwritten. Both node and signer
executables must be present, runnable on this host and report matching versions
before installation changes code. All three executables are staged before
replacement. Replacement is atomic per executable; keep worker and signer
stopped throughout an update. To select a custom endpoint, prepare the files
this way, edit `rpc_server`, then rerun without `--software-only`.

An explicit prefix selects the portable layout. Reinstallation preserves
compatible current configuration and state; it does not migrate an incompatible
legacy protocol:

```sh
sh install.sh --prefix /absolute/path/oracle-node2 --software-only
```

Its configuration remains `PREFIX/config.json`, with relative wallet/journal paths
under `PREFIX/state/`. No automatic migration to system paths takes place. Run
portable installations under a dedicated account and use an explicit service
configuration when operating them unattended.

Installation never initializes a wallet or spends funds. Start the Oracle
operator explicitly after configuration, wallet and funding are ready. See
[upgrade instructions](UPGRADE.md) and [executed Node 4 validation](FIFTY-VALIDATION.md).

The Linux archive also contains `docker/Dockerfile`, `docker/compose.yaml` and
`docker/entrypoint.sh`. Build their context from the extracted executable archive,
which includes the compiled node and pinned compiler. For a fresh standard
Docker installation, run from that extracted directory:

```sh
docker compose -f docker/compose.yaml build
docker compose -f docker/compose.yaml up -d oracle
```

Compose uses separate persistent volumes and does not initialize an operator
wallet. Keep those volumes for subsequent updates. The entrypoint can resume an
already enabled worker; inspect its enablement before recreating an existing
installation. A custom legacy deployment needs an explicit mount, UID/GID,
configuration and journal review; these commands do not migrate it. See
[UPGRADE.md](UPGRADE.md) before updating any existing wallet installation.

The managed installation ships `oracle-signer` and provisions a separate local
service identity. The encrypted credential and its root-only systemd host key
must remain outside source and executable archives. See [SIGNER.md](SIGNER.md).
