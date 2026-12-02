# Accepted-chain job discovery

The worker reads jobs through `getVirtualChainFromBlock` from its persisted SQL
cursor. Notifications only wake this scan; they never authorize a job or move
its cursor. The implementation uses the pinned Kaspa revision
`a41a333b08848f41bf737b72592e463a6011b8ac`.

Kaspa returns removed chain blocks from tip toward the common ancestor, added
blocks from ancestor toward the new tip, and accepted transaction IDs for those
added blocks. Transaction inclusion in an arbitrary DAG block alone is not job
acceptance. A transaction can be accepted again under a replacement anchor.

Sources: [Kaspa integration guide](https://kaspa.org/wp-content/uploads/2023/03/Integration_Guide_for_Kaspa_BlockDAG.pdf),
[pinned RPC service](https://github.com/kaspanet/rusty-kaspa/blob/a41a333b08848f41bf737b72592e463a6011b8ac/rpc/service/src/service.rs),
[pinned consensus converter](https://github.com/kaspanet/rusty-kaspa/blob/a41a333b08848f41bf737b72592e463a6011b8ac/rpc/service/src/converter/consensus.rs).

## Processing

Each worker tick performs one candidate chain scan. It either ingests a bounded
batch, applies a verified reorganization, or reports an unavailable dependency.
There is no nested scan retry loop.

1. Check mainnet synchronization, UTXO indexing and consensus freshness.
2. Read the accepted-chain delta. Validate response shape, ordered parent links,
   block identities and complete accepted transaction bodies, including merge sets.
3. Decode supported job payloads and reconstruct their covenant programs. Check
   live job outputs; malformed or already spent jobs are not executable jobs.
4. Reconstruct payment transitions and tracked input spends, then wallet deltas.
5. Commit jobs, payment state, wallet changes, history and cursor in one SQL
   transaction. A failure rolls back the complete candidate.

The chain delta is one historical snapshot. A later per-block `isChainBlock`
value belongs to a different snapshot and must not veto this batch. Block hash,
selected parent, timestamp, score and transaction completeness remain checked.
Live job UTXOs remain required before signing; frozen round snapshots also
verify current selected-chain membership. A fresh database also checks its final bootstrap ancestor before
establishing its first journal history.

## Reorganizations and recovery

A proven removed suffix is rolled back through the existing journal. Local
financial effects require verified wallet and transaction reconciliation.
Removed job origins and round snapshots are withdrawn; the scheduler excludes
such jobs until accepted again. Frozen signatures and uncertain input ownership
remain protected by the journal.

After rollback, the next tick reads from the ancestor immediately. If a fresh
reorganization proof has already changed or disappeared, no candidate is
committed: the next tick reads a fresh view. These normal changes are not scan
failures. An available backlog likewise continues without a polling pause.

| Path | On failure | Recovery |
| --- | --- | --- |
| Readiness or RPC | Retain cursor, report underlying cause | Retry on regular scan cadence after dependency recovery |
| Block/group/merge/response limits | Retain cursor and identify violated budget | Supply complete data or adjust the explicit operator budget |
| Malformed job payload or unsupported profile | Skip this job, continue accepted-chain processing | A valid later job is processed normally |
| Compiler or job UTXO lookup unavailable | Retain complete candidate | Retry without losing the job |
| Payment or wallet verification | Retain complete candidate | Re-read fresh bodies and proofs |
| SQL commit, capacity, disk or permissions | Roll back candidate and retain cursor | Repair storage and replay the same candidate |
| Invalid or unavailable reorg proof/history | Retain signed state and report cause | Restore the required verified history; never jump to the tip |

Every failed scan or downstream validation discards provisional block caches,
including bodies that initially passed scanning but failed a later identity
check. Transient corrupt responses therefore cannot poison future attempts.

Real dependency failures still need resolution: continuing past missing history
or an unwritable database would lose jobs or financial state. The worker does
not delete its journal or reset its cursor to conceal such failures.

## Diagnostics and verification

Each returned tick status exposes `discovery_error`, `discovery_more` and
`discovery_failure`. Scan failures include the innermost known phase and bounded, redacted underlying
causes; the root cause is retained across transport wrappers. `--once` prints
this diagnostic too. Worker logs also include it. Pruning, collection or
scheduling errors can abort a tick directly; their phase and causes are logged
by the worker loop. `--status` remains a read-only
view of durable data; it does not prove that the current scanner is healthy.

Offline regressions cover snapshot membership changes, malformed bodies and
responses, cache recovery, byte/count budget boundaries, batch splits, compiler
and UTXO outages, wallet verification failures, payment identity failures, SQL
rollback, reorganization, orphan quarantine, reacceptance and delivery deduplication.
Run `cargo test --locked --offline` with the pinned compiler available.
