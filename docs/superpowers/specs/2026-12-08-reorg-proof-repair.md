# Reorg proof repair investigation and design

## Incident and objective

The v2.0.5 live test indexed three jobs. One job completed activate, receipt, and admit with accepted-DAG proof. Two other activate transactions were acknowledged by local Kaspa RPC but the Signer reached its 120-second observation deadline. Main retained both as `send_started` and repeatedly failed its accepted-chain scan after selected-chain changes. A previously unresolved activation was also still present. These are real failed completion cases; an RPC acknowledgement is not proof of acceptance or rejection.

Restore eventual, bounded accepted-DAG observation and keep unrelated jobs responsive during long proof scans. Do not retry an ambiguous transaction, erase a durable intent, release its reservations, or treat a newer job head as proof of rejection.

## Investigation tasks

1. Reproduce the Main cursor failure using a selected-chain response whose sampled tip is earlier than the last hash in the same page. Confirm the durable cursor and acceptance-boundary disagreement.
2. Reproduce a Signer observation where the pre-submit tip is removed and a later replacement branch accepts the exact submitted txid. Count `submitTransaction` calls and verify the proof against a second chain view.
3. Reproduce three permanently unresolved intents while a new job becomes due. Measure whether proof workers occupy every shared RPC permit and prevent new work. Inspect actual live logs and journal rows without changing wallet or stored state.

## Repair rules

- Main must persist only the part of a selected-chain page through its sampled tip. It must not regard a later hash on that same selected path as off-chain solely because the tip moved between RPC calls.
- Main's pending proof scan must survive bounded selected-chain movement and reorgs without asserting an unsupported negative outcome. It may return unresolved and continue from a valid cursor. Only an exact accepted-DAG proof may mark an intent confirmed.
- Signer submits each txid at most once. Its reorg observation must be tested against a removed anchor and replacement selected-chain pages. Change Signer behavior only if a failing regression demonstrates a real defect. It returns success only after a stable accepted-chain proof; a timeout remains a technical error.
- Proof scans must not consume all RPC capacity needed to detect, collect, prepare, and submit unrelated jobs. The total RPC limit remains bounded, including at a load of 300 open jobs.
- Existing wallet identity, StakeV5/Fifty2 transactions, durable journal schema, old intent rows, and reservations are preserved. No automatic cleanup of ambiguous intents is included without a finality-safe conflict proof.

## Acceptance evidence

- The Main cursor and RPC-capacity regression tests fail on v2.0.5 and pass on the repair. The Signer reorg regression already passes on v2.0.5, so Signer production behavior stays unchanged.
- Full locked offline tests, formatting, release verification, archive audit, and a disposable installation pass.
- A signed patch release is loaded into the dedicated deployment only after its archive and image IDs match the pinned public key and manifest. Existing credential and database files are backed up and preserved.
- The live retest records indexed, queued, API, prepared, send, Signer acceptance, and Main journal confirmation times for three new jobs. The user creates those jobs. A timeout or unresolved intent is reported as a failure, never counted as a successful answer.
