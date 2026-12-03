# Changelog

## Unreleased

- Stop closed jobs immediately: cancel source requests, discard late results and prevent further submissions.
- Delete closed jobs from active storage without archives or permanent completion markers.
- Keep bounded reorg recovery and independently reconcile transactions already sent before closure.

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
