# Selected-DAG competing head spend recovery

## Observed failure

In the v2.0.6 three-job run, the signer submitted one activation for job `e67f9419…` and the local node rejected it because another transaction had already spent the same contract head. Main retained the `send_started` intent, as required for uncertain submission, but `pending_summary` blocked the whole job forever. The indexer later showed a different open head. The signer rejection alone does not establish a globally accepted competing spend.

## Required behavior

1. Keep the old exact transaction ID, intent, and input reservations durable and never resubmit it.
2. Scan accepted transactions from the intent's pre-submit anchor in bounded pages. Persist per-intent progress. A missing match or RPC error is unresolved.
3. Release the job-level block only after two stable selected-chain views show a *different* accepted transaction spending the intent's exact contract head, more than ten selected-chain blue-score steps deep. This evidence is provisional: a deep reorg can revoke it. A different spend of a funding input does not qualify.
4. Permit work only on a different currently open contract head. Never prepare another intent for the old head. Continue exact-TXID reconciliation of the old intent.
5. On selected-chain reorganization, atomically invalidate affected competing-spend proofs and scan cursors before dispatch. Preserve all wallet and financial journal data.
6. Bound RPC response size, accepted blocks examined per pass, in-flight work, and per-intent database state. Fail closed on incomplete or changing responses.

## Operational limits

The V2 RPC may return all mature blocks after the scan cursor even though each pass processes only 32. If an unresolved intent's cursor becomes very old while the service is offline, the 32 MiB response limit can prevent progress. The intent remains reserved until a safe recovery strategy is available. Conflict intents and archived input ownership remain durable financial records; they are not automatically pruned.

A reorg deeper than the short observation window can revoke a conflict after a newer intent has already been sent with the same Stake input. Both records then remain unresolved and logically reserve those inputs. The worker does not submit either transaction again or create a third overlapping attempt. Operator reconciliation may be needed to restore progress; the ten-score window is not a finality guarantee.

## Implementation boundaries

- Agent A: accepted-DAG conflict proof and tests in `Main/src/recovery.rs`.
- Agent B: additive durable cursor/proof tables and tests in `Main/src/store.rs`.
- Agent C: typed Signer result and pinned V2 transport and tests in `Main/src/signer_ipc.rs` and `Signer/pinned-oracle/src/kaspa/rpc.rs`.
- Main agent: integrate bounded scans and job/head gates in `Main/src/worker.rs`, review all changes, run full tests and release/install verification before claiming runtime success.

The live service is not switched to this code until offline tests and a fresh-install fixture pass. A live job test requires a user-created job; no old financial row is manually deleted.
