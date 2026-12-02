# V5-only validation — 4.1.0-preview.2

Executed on 2 December 2026 against this source tree, Rust 1.94.0 and the pinned
Kaspa/Argent dependencies. Three additional agents implemented and independently
reviewed the contract, runtime and wallet boundaries; the main agent integrated
and tested the complete tree. No open review findings remain.

## Completed checks

- **274 Rust tests passed**, no failures, ignored cases or filtered cases in
  `cargo test --offline --locked --no-fail-fast` (with two test threads).
- Full native Fifty2 lifecycle with all **50 distinct node answers**, fixed 2-KAS
  admission rewards, weighted median, caller finalization and refund passed.
- Native protected wallet activation/receipt/admission, stake installments,
  partial/full withdrawal, separate complete 0.5-KAS receipt refund, multi-input
  funding, uncertain sends and explicit retries passed.
- Accepted-chain executor preserves the frozen source choice through restart,
  first-birth DAA repair and a competing answer/reward. Scanner failure atomicity,
  cursor retention, reorgs, archive access and durable reservations passed.
- Removed operations fail before signing/cache release or publication. Frozen
  Fifty payloads authenticate actual pinned scripts, complete unique covenant
  output-state coverage and the activation job input; labels alone cannot
  authorize a historical transaction. Positive current transactions still pass.
- `cargo fmt --package oracle-node --check`, all-target Clippy with `-D warnings`,
  compiler checksum and all **45 StakeV5/Fifty2 source/artifact hashes** passed.
  The on-chain programs and compiler pins are unchanged.
- Release node and signer built. CLI release inventory/capabilities and early V4
  rejection passed without wallet or RPC access. Source and executable archives,
  SHA256 inventories and **17 isolated install/reinstall checks** passed.
- **17 isolated signer update guards** passed, preserving fixture wallet/journal
  bytes. Historical V5 journal filenames and application IDs remain compatible.
- **11 encrypted provisioning checks** passed with the real Rust signer and actual
  systemd host encryption inside a disposable container. Private material was not
  printed. Real systemd signer restart and container recreation preserved the same
  wallet identity, credential, host key, machine-id and eight persistent volumes;
  the worker could not read private material or request arbitrary digest signing.
  Test containers had no network, submitted zero transactions and cleaned up
  their temporary containers/volumes.

The release workflow independently requires the complete regression, pinned
program checks, installer checks and encrypted-container acceptance before
publishing a prerelease. It never replaces an existing tag or release.

## Scope

These are native VM, selected native consensus checks, synthetic RPC lifecycle
checks and isolated wallet/installer acceptance. They do not establish funded
public-network confirmation or use a production wallet. No active operator or
web service was upgraded by these checks.

Only StakeV5 and `oracle-fifty-atomic/2` are supported. Removed contract artifacts,
V4/Fifty1 builders and old paid-job execution are absent from the source and
executable packages. Historical journal names are storage continuity, not an
executable old protocol. Configuration, wallet identity and complete signature
history must be retained during update; see [UPGRADE.md](UPGRADE.md).

Local logs are retained under `.local/validation/v5-only-*` and excluded from
source/binary packages together with runtime state and private files.
