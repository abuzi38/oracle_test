# Stake-attested Oracle protocol

This document describes the original v4 stake family and the historical
`orakel-paid-job/2` job profile. Node 4 also uses this same stake family for
the atomic Fifty profile; see [README.md](../README.md) for its job flow.

The historical job profile is `orakel-paid-job/2`. Each job requests one exact
JSON field from each of one to three GET/POST APIs at one query time. Current
or past query times start immediately after accepted discovery; future times
wait until due. Values remain separate and retain their original JSON bytes.

## Stake and answer proof

`contracts/attested/attested_stake.ag` uses one authenticated covenant family for
both the live stake gate and historical answer receipts. Registration creates
gate output 0 with a 1 KAS carrier and the actual SOLUNI504E token output 1.
The canonical genesis has a zero birth, job, answer hash and round, and
`receipt=false`. It fixes the node key, network, token profile and token amount.
At least 7,000 SOLUNI504E must be locked.

The fixed **1 KAS** amount belongs to gate output 0. The paired token output 1
preserves the native KAS carrier supplied by the token inputs; it need not be
1 KAS. The original withdrawal contract returns all locked tokens to the node
key, preserves at least the token input's KAS carrier, and refunds the complete
1 KAS gate to that same key. Ordinary separate wallet inputs fund transaction
fees. Reward maturity does not impose a waiting period on owner withdrawal.

**Preview.2 recovery:** its live-stake reader incorrectly imposed a 1 KAS
minimum on the token output as well, so an otherwise valid deposit could be
confirmed but `--stake-withdraw` would stop locally with
`stake token native carrier is underfunded`. Preview.3 corrects discovery without
changing the contract, owner, token amount or original stake age. Update the
executables using the existing installation's guarded update procedure, retain
the wallet/configuration/signer and journals, then use `--stake-withdraw` with
that same configuration. Do not send another deposit or delete state as a
workaround. The corrected software still validates the live canonical pair,
node ownership, token program, matching birth and exact gate value before signing.

The first answer spends the actual gate/token pair. Native input DAA scores must
match and be nonzero; both inputs must be outputs 0/1 of the same transaction.
The contract records that original DAA permanently. Every continuation preserves
the amount, node, token profile and original birth. Reconstructing the canonical
zero-header genesis CovenantID rejects directly forged initialized gates and
receipts. A signature or a caller-provided date is insufficient.

An answer transaction consumes gate input 0 and token input 1, creates the
unchanged-value gate at output 0, token at output 1 and an authenticated receipt
at output 2. Separate funding pays its fee and the refundable **0.5 KAS receipt
carrier**. The receipt is authorized by the real gate and shares its CovenantID;
it records the node, network, job transaction ID, round, full payload hash,
original stake birth and exact amount. Early answers are allowed before payment
maturity without resetting the original stake age.

The payload is `ORAKEL-JOB-ANSWER\0v2\0 || network32 || jobTxId32 || nodeKey32 ||
roundLE8 || body`. The node signs the complete transaction with SIGHASH_ALL.
Consumers require the actual receipt program, canonical genesis identity and all
expected voting fields. Merely copying those fields into an arbitrary output
provides no proof.

Public `consume` preserves the receipt's full state, carrier and CovenantID.
Thus one Governor cannot destroy the evidence needed by another. Node-authorized
`reclaim` ends its UTXO availability and refunds the full carrier to that node;
transaction history still retains the original evidence. Each Governor must
separately enforce its own once-per-node/job/round voting rules.

## Payment and creator refund

Job creation locks exactly 2,100 SOLUNI504E for its creator and separately places
a 300 KAS reward pool plus a refundable 1 KAS carrier at output 3. The canonical
manifest hash identifies the immutable creation terms. The payment genesis has
`originalJobTxId=0`; its first claim records the actual creation transaction ID,
which subsequent claims preserve.

A claim consumes gate 0, token 1, payment 2 and a previously published matching
receipt 3. It creates gate 0, token 1, payment successor 2, exactly 1 KAS to the
node at output 3 and the unchanged receipt at output 4. Separate inputs pay fees.
The payment contract binds receipt node, network, job, round, original birth,
amount and full answer hash to the actual answer payload. A bare claim payload
without that receipt cannot collect the reward.

Payment maturity requires native absolute DAA locktime
`originalBirthDaa + 864000`. Consensus requires current DAA to exceed that
locktime, approximately 24 chain-hours at 10 BPS. Intermediate answers do not
restart it. The sparse Merkle paid-key set allows one payment per node key and
job; no reward or fee is deducted from the protected carrier. Creator refund
returns the remaining pool and carrier after the actual contract time lock.

## Independent verification and limits

The receipt proves ownership, amount, original native DAA and stake presence
when that answer was published. It does not prove the HTTP fetch time, exact UTC
deposit time, API truth, current continued staking, or independent human identity.
A later withdrawal does not invalidate the historical answer proof.

Artifact provenance and layout are in `contracts/attested/provenance.json`.
`tools/check-job-governance.sh` recompiles using the pinned local Argent/SilverScript
checkout, compares generated artifacts and runs the current builder, VM and
consumer tests. Original Kaspa validators use synthetic UTXOs/DAA in these tests;
this is not a funded mainnet confirmation or a full DAG acceptance proof.
