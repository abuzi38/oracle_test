# Parallel Oracle Jobs Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Let the deployed v2.0.4 node handle three to hundreds of simultaneous jobs with bounded resources, fair progress and no avoidable per-job wait, while preserving one-shot sending and reorg-safe wallet accounting.

**Architecture:** Main keeps a small state record per job and dispatches eligible work through separate bounded API, RPC/preparation and Signer lanes; no thread is created per waiting job. A short shared coordinator owns SQLite reservations and durable state changes; one Stake lane serializes Receipt/Admit for the single deployed StakeV5 pair. Main uses the Signer's exact accepted-chain proof for immediate confirmation, with bounded recovery and reorg rollback as fallback. Indexer uses accepted-order capture and an outpoint lookup instead of a job-by-transaction cross-product.

**Tech Stack:** Rust, Kaspa RPC, Unix-socket Signer, SQLite, Docker Compose.

**Spec:** `docs/superpowers/specs/2026-12-08-parallel-oracle-jobs.md`

## Global Constraints

- Target branch is `orakel-2` in `orakel-final-2-github-checkout`; running v2.0.4 is the baseline. Do not edit `oracle-node-1.0` for this change.
- Preserve StakeV5/Fifty2, the funded wallet identity, encrypted Signer isolation, journal compatibility, 2 KAS Admit reward validation and finality-aware reorg retention.
- Signer submits each transaction at most once. A transport timeout or uncertain proof never authorizes a resend or releases reserved inputs.
- Keep product and operator text in English; never place wallet credentials, runtime databases or API response bodies in logs or source packages.
- Three agents own disjoint files: Agent A `Indexer/`; Agent B Main scheduling (`Main/src/runtime.rs`, `Main/src/worker.rs`, `Main/src/indexer.rs`, `Main/src/config.rs`, new `Main/src/scheduler.rs`); Agent C Main chain/proof (`Main/src/chain.rs`, `Main/src/recovery.rs`, `Main/src/store.rs`, new `Main/src/acceptance.rs`). The lead owns metrics integration, documentation, merge and whole-project tests. The lead makes the only `worker.rs` integration edits after Agent B hands it off.
- A logical job record is not an OS thread. API, RPC, Signer and Stake capacities are separate, configurable and validated; the Signer connection cap is 16. The exact production caps come from the 300-job benchmark, not an arbitrary promise of 300 simultaneous sends.
- No live container replacement, funded test job or GitHub publication during the implementation and fixture-test stages. The operator creates any live trial jobs.

## Review Focus

- An API source never answers: its job may remain waiting, while other jobs finish; Task 3 tests this.
- Two jobs choose the same funding outpoint: only one gets the reservation and the other waits for a new input; Task 3 tests this.
- The selected tip advances without a reorg: cursor validation stays valid and does not freeze all jobs; Task 2 tests this.
- Signer reports a wrong transaction ID or an accepting block that leaves the selected chain: no confirmation and no resend; Task 4 tests this.
- Process dies after `send_started` but before the reply: restart keeps the intent and reservations, scans for acceptance and does not resubmit; Task 4 tests this.
- Three hundred jobs arrive together: bounded threads and memory, every due job eventually dispatched, no repeated full JSON parse on every tick; Tasks 2, 3 and 5 test this.
- Three hundred Receipt/Admit jobs share one Stake pair: only its current successor is spent, and the next eligible job starts promptly after accepted confirmation; Tasks 3–5 test this.

---

### Task 1: Baseline and per-job latency evidence

**Files:** Modify `Main/src/runtime.rs`, `Main/src/worker.rs`, `Indexer/src/engine.rs`; create `docs/PERFORMANCE.md`. Lead owns the logging schema and final integration edits; Agent A/B add only their own stage events.

**Interfaces:** Structured events carry `job_id`, `txid` where applicable, `stage`, and UTC timestamp. Stages are `indexed`, `queued`, `api_start`, `api_done`, `prepared`, `stake_wait`, `send_started`, `signer_accepted`, `journal_confirmed`; aggregate gauges include due/ready queue depth and age, active API/RPC/Signer/Stake slots, pending proof age, and throughput. No payload or credential field.

- [ ] Write a fixture test that extracts three job timelines from structured events and reports `indexed→queued`, `queued→api_start`, `api_done→prepared`, `stake_wait`, `send_started→signer_accepted`, and `signer_accepted→journal_confirmed` separately.
- [ ] Run that test and verify it fails because stage events are absent.
- [ ] Emit the stage events at the existing durable transitions, and document the field schema and the measured v2.0.4 baseline in `docs/PERFORMANCE.md`.
- [ ] Run the fixture test and verify all intervals are calculated per job, with no API response body or wallet secret in the output.

### Task 2: Fast, safe Indexer capture and cheap cursor health (Agent A and Agent C)

**Files:** Agent A modifies `Indexer/src/chain.rs`, `Indexer/src/main.rs`, `Indexer/src/engine.rs`, `Indexer/src/protocol.rs`, `Indexer/src/store.rs` and their module tests. Agent C modifies `Main/src/chain.rs` and its module tests. These are separate ownership areas.

**Interfaces:** Indexer still delivers the same SQLite snapshot schema and ordered anchor commits. A new `meta.jobs_revision` counter changes in the same transaction only when the jobs projection changes, including rewind, so Main can avoid full snapshots on unrelated DAG anchors. `ChainVerifier::cursor_health(&str) -> Result<ChainHealth>` keeps its public shape; its implementation checks selected-chain lineage without requiring a motionless tip. `validate_before_submit` still checks the exact input UTXOs.

- [ ] Add failing tests for three accepted jobs in one anchor, a close in that anchor, a missing block body, and a branch change during capture; assert identical ordered SQLite state or no cursor advance.
- [ ] Add a failing 300/1,000-job fixture with many unrelated accepted transactions; assert recognizer work grows with transaction inputs and matched heads, rather than all transactions multiplied by all jobs. Compare final projection and undo records with the existing reference path.
- [ ] Add failing Main tests for an advancing selected tip with no removal and for a removed cursor; assert healthy and rejected respectively.
- [ ] Build a batch-local `current_outpoint → tracked_job` map after rewind; update it after each authenticated successor. Fetch block bodies with bounded parallelism and an in-batch cache; apply transactions in accepted order and commit an anchor only after all required bodies and branch checks succeed.
- [ ] Update `meta.jobs_revision` atomically on effective job changes and reorg undo, leaving existing schema-version readers compatible; test that unrelated anchors do not increment it and a rewind of a changed job does.
- [ ] Replace the Indexer full poll delay after a transient defer with a short capped retry; prevent a tight failure loop.
- [ ] Replace Main's stable-tip requirement with a bounded `getVirtualChainFromBlock` lineage check; keep input-UTXO validation unchanged.
- [ ] Run `cargo test --locked` in `Indexer/` and `Main/`; verify all new cases pass and unchanged SQLite snapshots compare equal.

### Task 3: Bounded independent job workers (Agent B)

**Files:** Create `Main/src/scheduler.rs`; modify `Main/src/runtime.rs`, `Main/src/worker.rs`, `Main/src/indexer.rs`, `Main/src/lib.rs`, `Main/src/config.rs` and their module tests. Agent B owns `worker.rs` until this task is reviewed.

**Interfaces:** A registry entry is keyed by `(job_id, current_head_outpoint, generation)` and stores due time, phase and task state; 300 entries do not mean 300 threads. Separate bounded lanes handle API collection, RPC/preparation and Signer calls; a bounded ready queue uses weighted phase fairness (two phase-1 dispatches for one phase-0 dispatch, then age-based promotion). On overflow, candidates remain discoverable in Indexer SQLite and are revisited by a stable keyset cursor. The coordinator alone calls `Store::freeze`, `Store::reserve_intent`, `Store::mark_send_started` and `Store::confirm`. A separate single-flight Stake gate owns Receipt/Admit spends until the accepted successor is visible. Configured lane sizes are tested against HTTP's existing default of eight network slots and Signer's hard cap of 16 connections; no lane may silently exceed either limit. Existing `SignerClient::submit_oracle` remains one-shot.

- [ ] Add failing tests with three jobs and a blocked API in job A; assert B and C collect and prepare without A finishing. For independent inputs they may call Signer concurrently; for shared Stake inputs they send in accepted-successor order without a 30-second scheduler gap.
- [ ] Add failing tests where two jobs select the same funding outpoint and where one job appears twice with the same head; assert one reservation per outpoint and one `send_started` per job/head/action.
- [ ] Add failing tests for a job closing or moving to a new head while its API request is active; assert its stale result never reaches `send_started`.
- [ ] Add failing 300-job tests for bounded OS thread count, bounded ready queue, all eligible IDs eventually visited, and phase-0 progress under continuous phase-1 load.
- [ ] Expose a short consistent due-job SQL projection and keyed full-record reads in `Main/src/indexer.rs`. Refresh the registry on `jobs_revision` changes, filter `query_at` before expensive chain RPC, and keep keyset pagination within a short consistent snapshot. Never hold an SQLite transaction across network calls. Recheck cursor, head and generation after paged reads so a reorg cannot hide a job.
- [ ] Move collection and read-only preparation into bounded lanes. Wake scheduling on Indexer changes or poll at no more than 250 ms when jobs are eligible; do not sleep after each successful action. Route durable freeze, head recheck, reservation and send-state transition through the coordinator, without blocking it on API work or long Signer waits.
- [ ] Keep activation, receipt and admit sequential within one job. Serialize shared StakeV5 Receipt/Admit spends, release the Stake lane only after an accepted successor is established, and immediately schedule the next waiting job. Scope transient RPC errors to their task instead of a global pause.
- [ ] Run `cargo test --locked` in `Main/`; verify concurrency, exclusivity and cancellation tests pass under repeated execution.

### Task 4: Immediate accepted-chain confirmation (Agent C, lead integration)

**Files:** Create `Main/src/acceptance.rs`; modify `Main/src/recovery.rs`, `Main/src/store.rs` and their module tests. After Agent B hands off `worker.rs`, the lead changes its Signer-reply path and `Main/src/lib.rs` to call the new proof verifier and bounded scanners.

**Interfaces:** `verify_signer_acceptance(rpc: &dyn Rpc, expected_txid: &str, signer_proof: &crate::signer_ipc::AcceptedProof) -> Result<ChainAcceptance>` checks the Signer's exact-ID proof against the local expected ID, verifies current selected-chain membership and reads block DAA. Main passes the resulting `store::AcceptedProof` to existing `Store::confirm`, then queues the block for orphan audits. A failed verification leaves `send_started` intact for `find_accepted_through_cursor` recovery.

- [ ] Add failing tests for valid Signer proof, wrong txid, wrong/removed block and RPC timeout; assert only a current proof confirms. Add a reorg-at-commit test: either reject a stale generation before confirmation or roll back a proof removed just after commit.
- [ ] Add failing crash/restart test with `send_started` and no Signer reply; assert recovery can confirm it without a second submit and reservations survive until resolution.
- [ ] Add a failing 300-intent test for pending and confirmed proof reconciliation; assert the scan queue is bounded, no 30-second per-intent gap remains, a single failed RPC does not block unrelated jobs, and compaction waits for unresolved startup proofs.
- [ ] Implement bounded proof verification using the Signer's accepting block, a selected-chain membership check and `getBlock` DAA; do not scan from the pre-submit anchor on the normal success path.
- [ ] Wire accepted replies to immediate atomic journal confirmation. Replace one-at-a-time 30-second pending/confirmed scans with bounded concurrent reconciliation, keeping `send_started` reservations until exact acceptance is proved. Add a schema-compatible index on `intents(accepting_block)` for reorg rollback. Keep confirmed orphan rollback after a later reorg.
- [ ] Run `cargo test --locked` in `Main/`; verify the fast path, fallback, 2 KAS Admit check and rollback tests pass.

### Task 5: Integration, sequential gates and controlled trial (lead)

**Files:** Modify `docs/PERFORMANCE.md`, `docs/ACCEPTANCE.md` and the relevant Docker/example configuration only if configuration changed. No runtime wallet files enter the repository.

**Interfaces:** The three services keep their existing external contracts. Release notes report software intervals separately from API and accepted-DAG time.

- [ ] Review the three agents' diffs and file ownership, merge them, and confirm the worker/proof handoff compiles without duplicate state ownership.
- [ ] Run formatting, unit tests and release builds in `Indexer/`, `Signer/` and `Main/` one after another; record each command and result.
- [ ] Run the deterministic three-job fixture, blocked-API fixture, same-UTXO/Stake fixture, advancing-tip/reorg fixture and crash/restart fixture in that order. Require API start within 2 seconds of visibility for all three available slots and `api_done→permitted send_started` under 2 seconds with fast mocked dependencies; record Stake queue time separately.
- [ ] Run 300- and 1,000-job fixtures with foreign transactions and reorgs. Assert fixed thread/connection caps, no queue overflow loss, no starvation, no duplicate send, bounded SQLite/WAL/memory growth, and a complete 300-intent recovery pass without a per-intent 30-second delay. Benchmark multiple lane sizes and record throughput plus p50/p95/p99 wait per phase before selecting defaults.
- [ ] Build fresh disposable Docker images and run all three services against a local fixture wallet and test chain. Verify Indexer list transitions, Signer one-shot behavior, Main journal confirmation and no duplicate txid.
- [ ] Compare real-node three-job timelines to the v2.0.4 baseline. Report API, scheduler, Stake-queue and DAG times separately. Document the throughput ceiling of one Stake pair; do not claim all 300 jobs can be sent in seconds with that wallet.
- [ ] Only after fixture gates pass, coordinate a controlled live trial with operator-created jobs and a single funded Main instance; verify each accepted Admit, 2 KAS reward, reorg handling and log/DB health. Publish or replace the running installation only under the operator's release/deployment instruction.
