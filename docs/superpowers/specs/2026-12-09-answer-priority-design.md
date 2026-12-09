# Oracle admission latency design

## Intent

Reduce the time until a live job's answer is admitted to the Fifty2/Fifty3 contract when several jobs compete for one StakeV5 registration. The observed `653a...27a9` job was detected at 00:51:01.987 UTC, sent a receipt at 00:51:37.105, and had no local admission in the observed log. A receipt is only a prerequisite; admission writes the answer into the job and pays the reward.

## Constraints

- Keep the wallet, stake identity, protocol artifacts, Indexer, Signer, financial journal, and accepted-DAG proof rules intact.
- Only one receipt or admission may spend the live stake gate at a time. Never use an unconfirmed successor gate.
- Never send a stale job head or duplicate financial attempt. Revalidate at preparation and submission as today.
- Bound queue memory and preserve progress for hundreds of jobs and across reorgs.

## Approaches

1. Keep ID order. It is safe but a later detected job can overtake an earlier one, as seen in the live test.
2. Queue phase-one work by first accepted detection time and prioritize a job with a confirmed receipt for admission. This completes in-progress answers before starting more receipts. Use the existing journal only as a scheduling hint; live contract validation remains authoritative. **Chosen.**
3. Use multiple stake registrations or unconfirmed transaction chains. This changes funding and maturity or accepted-chain safety; it is outside this change.

## Behavior

The Indexer read view exposes `first_seen.accepted_at_ms` as a scheduling key without changing the Indexer database. Main uses its confirmed receipt journal to identify likely admission candidates. Phase-one admissions run before phase-one receipts; within each class, older first-seen jobs run first, then job ID. Phase zero retains bounded opportunities. If a candidate is stale or no longer admissible, existing live checks reject it. The journal and stake lock continue to prevent conflicting sends. Timing logs distinguish `receipt` and `admit` so future measurements use the actual contractual completion.
