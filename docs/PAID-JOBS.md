# Creating and operating stake-attested jobs

New jobs use `orakel-paid-job/2`: name, one to three JSON API sources, selected
field, optional GET/POST details and one `query_at` timestamp. There are no
interval controls. A past/current date means immediate execution after discovery;
a future date is scheduled. The builder defaults to a five-minute service/refund
window. Handwritten jobs may use another positive single-query window; repeated
intervals and value conversion are rejected.

The creator provides 2,100 SOLUNI504E, a separate 300 KAS reward pool and its
refundable 1 KAS carrier, native carriers and the calculated network fee. The
current token program permits up to three token inputs; unused tokens return to
the same wallet. All node rewards are exactly 1 KAS once per node key/job.

`oracle-node --job-builder request.json` handles `make-manifest`, `manifest-info`,
`build`, `prepare-create`, `prepare-refund`, `finalize` and `token-address` without
reading a wallet or broadcasting. The web builder is a transport to this Rust
implementation. It does not have a Python contract/compiler fallback. External
wallet finalization checks the exact reviewed intent, SIGHASH_ALL, scripts and
transaction mass before returning a broadcastable transaction.

Creator refund uses the actual current payment successor and original job pledge;
a closed, changed, unavailable or spent head fails closed. It never substitutes
an obsolete genesis payment after a reward was collected.

## Node operation

Create a wallet only for a new installation. Existing installations retain the
same encrypted credentials, public identity and complete journals. Deposit and
withdrawal remain explicit operator commands:

```sh
oracle-node --config config.json --stake-deposit 14000
oracle-node --config config.json --stake-withdraw
```

A deposit locks at least 7,000 SOLUNI504E in the current canonical stake contract,
using up to three verified token inputs. Its immutable descriptor is journaled;
the running node discovers its actual live gate/token successors. Native DAA at
the first controlled spend establishes the original deposit coordinate.

Each published API answer executes that stake and creates a 0.5 KAS authenticated
receipt carrier from separate native funding. The carrier is refundable and is
not a network fee. Early answers preserve the original birth. Claims wait until
`originalBirthDaa + 864000`, approximately 24 hours, and must spend/preserve an
actual receipt for exactly that answer. Exact API values are frozen durably before
signing and retained across retries and restarts.

API requests can run concurrently across jobs. A node's own stake transitions
serialize; stakes of different nodes are independent. Shared job-payment claims
also serialize. The durable journal reserves selected inputs and reconciles
accepted conflicts before rebuilding; uncertain submissions retain their exact
signed bytes. Finite budgets, missing native fee funding and unavailable network
dependencies can prevent immediate completion.

## Protocol upgrade

Older stake contracts and response formats are not accepted as current proofs.
A software update cannot alter their deployed code or manufacture the missing
original-birth invariant. Moving the same tokens requires explicit withdrawal
using the matching old release, then a new current-contract deposit with a new
birth and payment waiting period. Keep the same wallet key and all historical
recovery records. Updating software performs neither financial transaction.

Advanced current operation names are `attested-register`, `attested-answer`,
`attested-claim`, `attested-withdraw` and `attested-reclaim`; no old governance
operation is silently translated. See [protocol invariants](JOB-GOVERNANCE.md),
[security checks](JOB-GOVERNANCE-SECURITY.md) and [upgrade](UPGRADE.md).
