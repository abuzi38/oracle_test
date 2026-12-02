# Executed protocol validation

These checks exercise the current stake-attested sources and generated artifacts.
They do not establish funded mainnet deployment, GitHub publication or inclusion
under every network condition.

| Check | Executed result |
| --- | --- |
| Full Rust regression suite | 306 tests passed |
| Clippy, all targets | Passed with warnings denied |
| Optimized release executables | Built successfully |
| Release archives and disposable install/reinstall | Passed, including 15 installer checks |
| Pinned compiler artifact reproduction | Exact artifact-tree match |
| Attested builder, consumer, covenant VM and job-profile integration | 22 tests passed |
| Job-builder library tests, including real token creation and refunds | 9 tests passed |
| Web Rust-bridge Python tests against staged current-profile code | 29 tests passed |
| Web form/review/interaction JavaScript tests against staged code | 47 tests passed |
| Isolated installer/update checks with synthetic data | 15 checks passed |
| Encrypted wallet provisioning with real Rust signer and systemd credentials | 11 checks passed |
| Real systemd signer restart and full container recreation | Passed; same identity, encrypted credential and machine-id |

The covenant suite has ten entries, including two independent Merkle-reference
tests. It executes generated gate/token/receipt scripts, first and repeated
answers, canonical genesis rejection, immutable field substitution, native
original-birth maturity, protected withdrawals and receipt reclaim, real-receipt
reward claims, missing/wrong-job receipts and duplicate payments. Native context
checks use selected original pinned Kaspa validators with synthetic UTXOs and DAA;
they do not run a full consensus DAG.

Installer checks prove abort-before-executable-replacement for old configuration,
old nonempty journals and missing configuration with retained wallet data. They
compare retained wallet, journal, credentials and lock bytes. No production key,
wallet, stake or service is used by these fixtures.

Current web files were tested in a separate staging directory. Their test results
are not a claim that the running web backend has already been replaced. GitHub CI, download verification and live deployment must each be recorded
separately when executed.

Compiler/source pins are in `contracts/attested/provenance.json`. Reproduce the
contract and integration checks with `tools/check-job-governance.sh`; build and
release procedures are in [BUILD.md](BUILD.md) and [RELEASE.md](RELEASE.md).

The isolated signer lifecycle uses a synthetic wallet, eight newly created
persistent Docker volumes and no network. Real systemd loads the encrypted
credential into the signer UID 994; the worker cannot read private material.
Signer restart and full container recreation preserve the same key identity,
host key, machine-id and ciphertext without a password. No transaction is sent.
[Machine-readable evidence](ATTESTED-VALIDATION.json) records the exact tested
signer binary hash and fixture image.
