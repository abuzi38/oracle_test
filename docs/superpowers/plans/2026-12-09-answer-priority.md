# Oracle Admission Priority Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Complete the oldest waiting contract answer before starting later stake actions.

**Architecture:** Read first-seen time from the Indexer snapshot. Classify likely admissions using Main's confirmed receipt journal. Queue phase-one jobs by admission status and first-seen time, retaining live validation and the one-stake reservation. The journal classification is a hint, not an authorization.

**Tech Stack:** Rust 1.94, SQLite, existing Main crate.

**Spec:** `docs/superpowers/specs/2026-12-09-answer-priority-design.md`

## Global Constraints

- No changes to wallet identity, StakeV5/Fifty2/Fifty3 artifacts, Indexer service, Signer service, or journal schema.
- Preserve accepted-DAG verification, current-head checks, and stake-input exclusivity.
- Keep bounded paging and avoid loading all jobs into memory.

## Review Focus

- Missing or malformed first-seen time: deterministic fallback without crashing.
- Reorg after receipt confirmation: classification must revert when journal confirmation rolls back.
- 300 waiting jobs: every eligible job eventually reaches dispatch under bounded pages.
- Stale head: no new send merely because a priority hint is present.
- Restart with pending send: no duplicate spend or second stake preparation.

---

### Task 1: Indexer scheduling key

**Files:** `Main/src/indexer.rs`

**Interfaces:** Add `first_seen_ms: u64` to `DueJob`, populated from `first_seen.accepted_at_ms` in `due_page`; paginate by `(first_seen_ms, id)` with a safe fallback.

- [ ] Add failing due-page test with 300 IDs ordered opposite to accepted time and a legacy row without first-seen.
- [ ] Run the focused test and confirm expected failure.
- [ ] Add the read-only field; run focused and full Main tests.

### Task 2: Confirmed receipt hint

**Files:** `Main/src/store.rs`

**Interfaces:** Add `has_confirmed_receipt(job_id: &str) -> Result<bool>` using existing `intents_job_head` index. A rolled-back confirmation must return false.

- [ ] Add failing test for absent, confirmed, and rolled-back receipt.
- [ ] Run the focused test and confirm expected failure.
- [ ] Implement the query; run focused and full Main tests.

### Task 3: Bounded priority registry

**Files:** `Main/src/scheduler.rs`

**Interfaces:** Change `Registry::offer` to accept `first_seen_ms: u64` and `admission_hint: bool`; phase-one admission hints dispatch before receipt candidates, each sorted by `(first_seen_ms, id)`. Keep existing phase-zero share and capacity.

- [ ] Add failing tests for admission-before-receipt, oldest-first, stale-head replacement, and 300-job fairness.
- [ ] Run focused tests and confirm expected failure.
- [ ] Implement minimal registry changes; run focused and full Main tests.

### Task 4: Main integration and verification

**Files:** `Main/src/worker.rs`, `Main/src/runtime.rs` only if needed for logging.

**Interfaces:** Pass Indexer first-seen and journal admission hint to registry. Keep `choose_action` and all live checks authoritative. Emit action with send stage for measurement.

- [ ] Add failing worker/integration test for older admission and stale-head safety.
- [ ] Run focused test and confirm expected failure.
- [ ] Integrate hints and keep stake serializing paths unchanged.
- [ ] Run Main, Indexer, Signer unit suites; format, clippy, package checks; review all changes.
- [ ] Stage, update and verify the running three-service installation only after a reproducible release artifact is built.
