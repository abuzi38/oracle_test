# Changelog

## 1.0.5

- Add Fifty3 jobs with trusted server-clock scheduling and unchanged requested timestamps.
- Process independent jobs and source collections without shared retry waits.
- Reuse managed RPC sessions with bounded connection and request cleanup.
- Check frozen transaction finality against fresh chain state before retrying; retain strict signer time checks.
- Reconcile accepted transaction ancestors from trusted chain provenance without changing frozen transactions or financial journals.
- Preserve existing Fifty2 contracts, StakeV5 deposits, funding rules and wallet identity.


## 1.0.4

- Reconcile absent and null covenant IDs in wallet scans without changing retained proofs.
- Advance accepted job activation scans when ordinary wallet change was already cached.

## 1.0.3

- Match ordinary input proofs to Kaspa RPC covenant IDs without changing frozen transactions.
- Start HTTP request timeouts inside the network runtime so source collection can complete.

## 1.0.2

- Cancel source requests and discard late results immediately after accepted job closure.
- Delete closed jobs without permanent markers; retain bounded reorg recovery and financial journals.
- Preserve frozen source choices across multi-anchor reorganizations.
- Restore terminal source failures when closure is reorganized.
- Commit final send checks atomically with the financial submission state.
- Report job-worker initialization failures during startup.
- Check job state before manual worker submissions; reconcile confirmed or mempool transactions without resending.

## 1.0.1

- Reduce empty-scan database work and retain immutable block data across verified reorganizations.
- Wake job processing for actual work and completed collections without losing concurrent notifications.
- Emit compact daemon heartbeats while retaining immediate error diagnostics and CLI JSON output.
- Bound Docker journal storage without changing wallet or financial journal retention.

## 1.0.0

- Establish the standalone Oracle Node 1.0 source and release layout.
- Retain the 2 December 2026 StakeV5 and Fifty2 contract and runtime behavior.
- Provide English installation steps, command reference and operator instructions.
- Preserve existing wallet, signer, service and journal paths for compatible updates.
- Remove default cumulative storage caps and use indexed job scheduling and head lookups.
- Authenticate job companion funding before processing and preserve all valid origin hints.
- Isolate independent activation retries while retaining shared-stake reservations.
- Fund stake from verified local tokens and select valid bounded token combinations.
- Compact excluded nonnumeric observations without changing source selection.
