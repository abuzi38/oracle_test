# Oracle Node

This directory is the standalone Oracle Node 1.0 project. Keep existing sibling
projects and running installations intact.

## Workflow

- Use three additional agents for development: assign separate file ownership,
  review their results, integrate changes and verify the complete project.
- Use English for code, CLI messages and operator instructions.
- Keep README.md limited to installation, setup and actual commands.
- Keep modules focused; aim for 200–400 lines and at most 500 lines per product
  Rust file. Extract tests into separate files. Avoid compressed JSON macros.
- Preserve wallet identity, encrypted signer isolation, durable journals,
  reservations and storage compatibility.
- Preserve pinned contract sources and artifacts. Software version 1.0.0 uses
  StakeV5 and oracle-fifty-atomic/2; protocol version names are independent.
- Do not copy wallet files, credentials, runtime databases or build output into
  source control or release packages.
- Changes to a running service, funded transactions and release publication need
  an explicit task authorizing those actions.

## Layout

- `src/chain`, `src/storage`: accepted-chain scanning, validation and persistence.
- `src/daemon`, `src/http`: job scheduling, source requests and answer processing.
- `src/wallet`, `src/signer`: operator funds and isolated signing.
- `src/stake_v5`, `src/fifty`, `src/fifty_cli`: native contract builders.
- `contracts`: pinned .ag sources, generated programs and provenance.
- `tools`, `docker`, `.github`: installation, packaging and explicit releases.
- `tests`: regression and isolated installation checks.

## Checks

```sh
cargo +1.94.0 fmt --package oracle-node --check
sh tools/verify-compiler.sh
python3 tools/verify-contracts.py
cargo +1.94.0 test --locked --no-fail-fast
cargo +1.94.0 clippy --locked --all-targets --no-deps -- -D warnings
cargo +1.94.0 build --locked --release --bins
python3 tests/manage-signer-upgrade.py
sh tests/setup-kaspa.sh
sh tools/package.sh
sh tools/check-package.sh
```

Use `--offline` with a populated Cargo cache. Run privileged installer and
provisioning checks only in disposable fixtures. Report VM, local consensus and
public-network validation separately.
