# Fifty contract adapter verification

Verified on 2026-12-02 with Rust 1.94.0, transaction version 1. No live funds, RPC submission or wallet files were used.

Compiler provenance: Argent `9a9f4b107116d0b259fae629f200fa3b663e7e9d`, SilverScript `3ed973335b59269293564805cc2c58a14595ec03`, and Kaspa `a41a333b08848f41bf737b72592e463a6011b8ac`. The original compiled artifacts are reused unchanged; no new contract compilation is claimed.

## Immutable program evidence

| Program | Packaged artifact SHA256 | Equal to reference |
| --- | --- | --- |
| Job | `464ead404b86623c588576f62bffaa35aff4eb32d6ac545aeff09c6b04f5f65a` | Yes |
| Pledge | `38250baf3e36fc2cdab55d2859d9b5345ffe29aa6a2a31f3befe12261edf4243` | Yes |
| Consumer | `99688e974913477b4a2aba9c393263ac60d587e9360b4ed86a19cc78cf4c3e55` | Yes |
| Reader | `f8552a8b5028d39ca385a67dae424e0ff1972109dd410995ccc488b72a79a9c7` | Yes |
| Stake | `71d696716bf2991fb95578d7d9c8e61d1099695b7be9ec99d554996f73d660fb` | Yes |
| Token | `150957d0caf5b3524d1dba3d0520ad996585ac031ba10b2de795a55b52d5d432` | Yes |

The byte-for-byte comparison includes the complete JSON artifact, hence ABI, compiled bytecode and template hashes. Per-contract bytecode hashes and original absolute paths are in `.local/validation/fifty-artifact-comparison.json`; all packaged source/build inputs are listed in `contracts/fifty/SHA256SUMS`.

## Final verification command

```bash
CARGO_TARGET_DIR='/var/orakel/orakel 2.0/target' cargo +1.94.0 test --offline --locked --manifest-path /var/orakel/oracle-node-next/Cargo.toml --test fifty_vm -- --nocapture
```

Result: **6 passed, 0 failed**, including the complete 50-node native lifecycle. Complete final output: `.local/validation/fifty-vm-final.log`.

The suite checks the real pinned VM and local isolation/header/populated validators. Fixed compute/storage commitments are installed before signing; a separate signed clone is executed to assert coverage before lifecycle fixtures are evaluated. The submitted transaction is not changed to fit execution.

Cases: exact decimal canonicalization/precision/exponent limits; wallet genesis with token/native carrier change; raw manifest discovery and canonical genesis origin; activation; original stake and receipt; exact atomic 2 KAS node reward; correctly signed reward tampering; immature/wrong receipt/duplicate rejection; full 50-node SMT and weighted lower median; automatic phase 2; atomic wallet/consumer refund; covenant transport discovery; early owner override; empty result; public activation of an unbound consumer followed by owner-authorized recovery.

Scope: synthetic UTXOs and public fixture keys. These are native VM plus local isolation/header/populated checks, not full DAG consensus, live node/mempool acceptance, confirmation or hardware/browser wallet E2E proof.
