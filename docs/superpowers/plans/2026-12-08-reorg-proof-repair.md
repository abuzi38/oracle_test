# Reorg Proof Repair Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Repair accepted-DAG observation after Kaspa reorgs while keeping unrelated Oracle jobs responsive.

**Architecture:** Keep the existing Indexer, Signer, and Main boundaries. Main and Signer independently follow a bounded selected-chain cursor; neither invents a negative send result. Main reserves RPC capacity for the live job path while background proof scans remain bounded.

**Tech Stack:** Rust 1.94.0, Kaspa RPC, SQLite, Docker Compose, Ed25519 signed release archive.

**Spec:** `docs/superpowers/specs/2026-12-08-reorg-proof-repair.md`

## Global Constraints

- Preserve the active wallet, StakeV5/Fifty2 contracts, and durable financial journals.
- No resubmission of a `send_started` txid, no clearing it based on timeouts or a moved job head.
- Product and operator text remain English. Use locked offline builds and tests.
- Make changes only in the `orakel-2` source checkout; deploy a signed patch only after verification.

## Review Focus

- Removed pre-submit anchor followed by an empty page: test that Signer continues onto the replacement branch without resending; avoid a code change if this already passes.
- Sampled tip inside an added page: Main must persist the tip, not a later page tail.
- Tip changes between two acceptance reads: success requires the same accepting block on both selected-chain views.
- Long unresolved scans: new jobs must retain a free bounded RPC path at 300 open jobs.
- Journal restart after a timeout: exact txid and reservations remain until accepted proof or a separately designed finality-safe conflict proof.

---

### Task 1: Main cursor and acceptance proof

**Files:** `Main/src/chain.rs`, `Main/src/recovery.rs` and local tests in those modules.

- [x] Add failing tests for a page with sampled tip before the page tail, a moving tip during accepted-chain scan, and a removed cursor with no false acceptance.
- [x] Run the targeted tests against v2.0.5 and record expected failures.
- [x] Implement the minimal cursor/proof changes without changing journal schema or negative-outcome policy.
- [x] Run targeted tests, then `cargo +1.94.0 test --locked --offline` in `Main`.

### Task 2: Signer observation investigation and regression

**Files:** `Signer/src/chain.rs` and local tests in that module.

- [x] Add a mock-RPC test for a removed pre-submit tip, empty first replacement page, then exact txid acceptance. Assert one `submitTransaction` and double-view proof.
- [x] Run the test against v2.0.5. It passed, so no Signer production change is justified by this case.
- [x] Keep Signer production code unchanged because this regression demonstrates correct existing behavior.
- [x] Run targeted tests, then `cargo +1.94.0 test --locked --offline` in `Signer`.

### Task 3: Main responsiveness under unresolved proofs

**Files:** `Main/src/worker.rs`, `Main/src/reconcile_pool.rs` and local tests in those modules. Do not edit Task 1 files.

- [x] Add a failing test that occupies proof workers with unresolved scans and confirms a fresh job still obtains RPC capacity within a bounded time.
- [x] Run the test against v2.0.5 and record the expected failure.
- [x] Reserve one of the configured shared RPC permits for the live path. Keep the 300-job scan bounded.
- [x] Run targeted tests, then `cargo +1.94.0 test --locked --offline` in `Main`.

### Task 4: Integration, release, and deployment

**Files:** `docs/OPERATIONS.md`, `docs/RELEASE.md`, release metadata, and the dedicated deployment files. The primary agent owns this task.

- [ ] Review all three diffs and tests for journal, wallet, and transaction invariants.
- [ ] Run locked offline tests and formatting for Indexer, Signer, Main and release tooling tests; run a disposable installation/upgrade fixture.
- [ ] Build a signed patch archive with the existing local signing key; verify it with the independently pinned public key and audit its contents.
- [ ] Publish the GitHub release without transferring the private signing key; download it back and compare the archive hash.
- [ ] Stop the dedicated services in order, back up stopped-writer SQLite state, load verified images, check IDs, restart in order, and inspect live health. Preserve all old intents and credentials.
- [ ] Ask the user to create three new jobs only after the deployment is ready; measure each stage and report any unresolved outcome explicitly.
