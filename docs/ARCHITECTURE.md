# Execution and module boundaries

| Module | Responsibility |
| --- | --- |
| `cli.rs`, `main.rs` | Parse commands, process lock, signals, scan/service cadence and bounded shutdown |
| `config.rs` | Strict typed configuration, owner-only credential access and operator budgets |
| `chain/` | Multiplexed direct RPC, accepted-chain discovery, current membership, frozen round cutoffs and eligibility |
| `daemon/discovery.rs` | Validate accepted jobs, apply discovery atomically and recover verified reorganizations |
| `daemon/scheduler.rs` | Fair per-job dispatch and one in-flight owner per round |
| `http/` | Concurrent source collection, cancellable budgets, validated destinations and exact field extraction |
| `daemon/publication.rs`, `reconcile.rs` | Single off-scan publication owner, bounded queues, immutable retry and confirmation |
| `publisher.rs`, `wallet/` | Verified funding selection, native transaction building, signatures, input proofs and actual VM/mass checks |
| `storage/` | SQLite transactions, shared reservations, outboxes, recovery journal, quotas and finality-aware cleanup |
| `protocol/` | Strict canonical jobs/results, wire envelopes, exact API token selection and commitment validation |
| `job_builder/` | Paid manifest compilation, canonical funding and composed refund; strict external-wallet finalization |
| `attested/`, `governance/` | Current stake/receipt/payment artifacts, strict answer envelopes, public Merkle proofs and consumer verification |
| `daemon/rewards.rs`, `storage/rewards.rs`, `chain/rewards.rs` | Single-query jobs, canonical stake/receipt continuation, durable claims, accepted payment heads and reorg conflict evidence |
| `contracts/` | Exact embedded sources and token profile; inspectable through the CLI |

## Processing flow

1. Check synchronized Mainnet RPC and UTXO indexing. Replay complete selected-chain
   acceptance groups from the durable cursor. Every required body must be present;
   missing evidence or capacity rejects the complete group without cursor advance.
2. Reconstruct a job's scripts and validate its actual outputs and token lineage.
   Store its accepted origin and frozen round eligibility anchors atomically.
3. Schedule due rounds fairly across jobs. Collections own a bounded worker slot;
   their sources execute concurrently within HTTP and DNS budgets. Deadlines,
   destination checks, credentials and the original observation window remain bound.
4. Hand collected values directly to the separate serial publication owner. It
   prepares a result using verified unreserved funding, preserves exact values,
   signs it, validates actual scripts/mass and stores its immutable payload and
   reservations before network submission. A moving scan cursor is allowed only
   while accepted origin and frozen round proof remain valid.
5. A bounded fair outbox pass reconciles confirmation or retries the same frozen
   transaction. Ambiguous submission never creates a replacement signed statement
   or releases inputs without independent proof.
6. Cleanup removes expired/finalized records only after required time and recovery
   conditions. Wallet result ownership survives report cleanup. A removed
   confirmation returns retained transactions to reserved submitted state.

Slow HTTPS and publication work are isolated from scanning. RPC clients share a
multiplexed connection without holding a global request lock. SQLite immediate
transactions coordinate discovery, operator preparation and publication; two
writers cannot reserve the same input. The database itself has one daemon lock.

## Extension points

`chain::rpc::Rpc` isolates consensus I/O for alternate adapters and deterministic
failure fixtures. HTTP transport has its own validated boundary. The scheduler
owns round admission; the publication worker owns signing/sending; storage owns
atomic state transitions. Add new behavior at these boundaries and preserve their
existing commitment, reservation and cancellation checks.

Current jobs use profile 2 and the stake-attested answer domain. Every published
answer executes the actual stake gate/token pair and creates a same-CovenantID
receipt. Claim transactions additionally spend and preserve an existing receipt,
with native locktime based on immutable original deposit DAA. See `JOB-GOVERNANCE.md`
for the exact output layout and consumer obligations. Older deployed contracts
require separate recovery and a new current deposit; they are not current proofs.

## Evidence and trust

Kaspa supplies accepted consensus data. The node validates the job, authorization
and transaction proofs it uses; it is not a separate consensus implementation.
An operator signature proves the statement and commitment, not the truth of an
external API. Read `CONTRACT-SECURITY.md` and `VALIDATION.md` for exact tested scope.

## Managed signing boundary

The worker reads a public wallet descriptor. `wallet/mod.rs` sends bounded Unix
socket requests to `oracle-signer`; `signer/server.rs` verifies kernel peer IDs,
`signer/policy.rs` checks job/transaction policy and independent chain proofs, and
`signer/journal.rs` freezes signed responses before delivery. Report signatures
and their publication transaction are produced together. Root operator commands
retain root socket credentials while using the worker filesystem identity, so
logs, locks and SQLite sidecars keep their worker ownership. Daemons run as the
worker account.

`tools/manage-signer.py` owns explicit creation and same-key migration. systemd
provides the decrypted credential only to the separate signer account. See
[SIGNER.md](SIGNER.md) for initialization, unattended operation and recovery.
