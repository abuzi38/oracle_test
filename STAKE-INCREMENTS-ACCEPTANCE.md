# Stake increments: acceptance specification

Scope: Oracle Node `4.1.0-preview.1`, with explicit installment-capable v5
stake/Fifty2 and preserved v4 stake/Fifty1 behavior. These cases describe the
acceptance requirements; recorded implementation results are in
[the wallet review](WALLET-RECLAIM-REVIEW.md) and
[the validation report](PRUEFERGEBNIS.md). They do not claim a production deployment.

All cases use synthetic keys, UTXOs and synchronized RPC fixtures. No production
wallet, signing service or funded network transaction is needed for acceptance.

## Required behavior

One SOLUNI504E is exactly 100,000,000 atoms. One tier is exactly 7,000 SOLUNI504E,
or 700,000,000,000 atoms. Every positive representable deposit is allowed,
including an initial deposit below one tier. Confirmed accepted increments
increase the same owner's total. The amount-derived tier count is integer
division by 700,000,000,000; a remainder cannot create another tier. Eligibility
also depends on the separately specified maturity and job rules.

An owner can withdraw the full live stake even when its total is below one tier.
Withdrawal returns every locked token to that owner's wallet. The native KAS
carriers remain protected according to the applicable contract; ordinary wallet
funding pays fees. Tier eligibility is not a withdrawal requirement.

The versioned profile is v5 stake with `oracle-fifty-atomic/2`. Administrative
commands require explicit `--stake-profile v5`; managed installations use the
existing root-authorized signer. The default v4 commands keep their old meaning.
The implementation never merges a v4 stake into v5 or accepts a caller-supplied
total without canonical contract and live input proofs.

## Amount parsing and arithmetic

| ID | Input or sequence | Exact expected result |
| --- | --- | --- |
| A01 | `0.00000001` | Accept exactly 1 atom; 0 tiers. |
| A02 | `3000`, then `4000` | Accept 300,000,000,000 then 400,000,000,000 atoms; confirmed total 700,000,000,000 atoms, 1 amount-derived tier. |
| A03 | `14000` | Accept 1,400,000,000,000 atoms; 2 amount-derived tiers. |
| A04 | `6999.99999999`, then `0.00000001` | First total 699,999,999,999 atoms, 0 tiers; final total 700,000,000,000 atoms, 1 tier. |
| A05 | `7000`, then `6999.99999999`, then `0.00000001` | Tier counts 1, 1, 2; no rounding at either boundary. |
| A06 | `3000.12345678` | Accept exactly 300,012,345,678 atoms. |
| A07 | `0`, `0.0`, `0.00000000` | Reject before signing, reserving inputs or creating a transaction. |
| A08 | `-1`, `+1`, `1e3`, `NaN`, `Infinity`, `.1`, `1.`, `1,5`, whitespace, empty string | Reject as invalid decimal syntax. |
| A09 | `0.000000001`, `1.000000000` | Reject excess precision; do not truncate or round. |
| A10 | `92233720368.54775807` | Parse exactly `i64::MAX` atoms, the token amount limit. Separate funding/contract limits may reject building, with no overflow or submission. |
| A11 | `92233720368.54775808`, `18446744073709551616` | Reject token-range/decimal overflow before signing. |
| A12 | Existing total `i64::MAX - 1` atoms, increment 1 atom; then another 1 atom | First sum fits exactly; second is rejected before signing. Never wrap, saturate or lose an atom. |

Parsing tests must inspect the exact integer, not a formatted floating-point
value. For every rejected operator request, assert no new signed payload,
reservation or submission exists. If validation needs read-only chain discovery,
that does not count as a submission.

## Lifecycle and accounting

| ID | Setup/action | Required evidence |
| --- | --- | --- |
| L01 | Fresh owner deposits 3,000, confirms, restarts, then deposits 4,000 and confirms | Durable total is 7,000; both contributions are counted exactly once; same owner; no second independent tier identity. |
| L02 | Deposit 3,000; second increment is prepared or submitted but unconfirmed | Confirmed stake remains 3,000. Display pending amount separately; it creates no eligible tier. |
| L03 | Retry the same increment after timeout and restart | Reuse the durable attempt or its authorized same-input replacement; do not deposit twice or reserve a second set of financial inputs. |
| L04 | Confirmed increment is removed by a reorg, then returns | Live total and eligibility follow the canonical UTXOs; reservations and attempt history remain coherent; returning the same accepted contribution cannot double-count it. |
| L05 | 3,000 stake, full withdrawal | Return exactly 300,000,000,000 token atoms to the same owner; protected KAS carriers refunded/preserved as specified; fee comes from separate ordinary funding; live total becomes zero after acceptance. |
| L06 | 1-atom stake, full withdrawal | Return exactly 1 atom with the same carrier/fee guarantees; no 7,000 minimum and no reward-maturity wait. |
| L07 | 3,000 + 4,000, full withdrawal | Return all 700,000,000,000 atoms. No contribution or change output remains unintentionally locked. |
| L08 | 14,000 stake, full withdrawal | Return all 1,400,000,000,000 atoms; eligibility becomes zero only according to canonical spend status. |
| L09 | Insufficient separate ordinary KAS funding for increment or withdrawal | Fail without submission or loss of tokens/carriers. A later retry with funding uses the same canonical stake identity. |
| L10 | Token carrier 70,040,020 sompi; gate carrier 100,000,000 sompi | Deposit/increment where supported and full withdrawal pass exact VM checks; never impose a second 1-KAS minimum on the token carrier. |
| L11 | Forged total, other owner's increment, wrong token/profile/network, changed origin, mismatched paired DAA, missing/spent proof | Reject before signing. Canonical scripts and live proofs determine amounts and authority. |
| L12 | Two concurrent operator increment/withdraw commands | Existing operator lock/reservation discipline prevents conflicting independent spends. No implicit automatic withdrawal or new deposit is triggered. |

For successful synthetic transactions, verify the exact final signed bytes with
the pinned VM and current mass/fee policy. Assert token conservation, all output
owners, every protected native carrier, exact fee balance, and unchanged committed
budgets after signing. Mocked RPC success alone is insufficient.

## Version compatibility and existing wallet protection

| ID | Setup/action | Required evidence |
| --- | --- | --- |
| C01 | Existing valid v4 stake under preview.3 | Discovery and explicit full withdrawal remain supported; adding an installment either follows an explicitly supported versioned path or fails clearly without modifying the old stake. |
| C02 | Existing protected signer wallet, public descriptor, credential and journals; software update and restart | Same node key, wallet address and signer identity; old immutable attempts/reservations retained; no wallet regeneration, journal reset or contract restamping. |
| C03 | Existing pending v4 receipt/admission or stake operation | Upgrade cannot reinterpret its bytes under a new profile, unlock its reservations or silently submit a different financial action. |
| C04 | Unsupported legacy/profile stake | Report incompatibility explicitly. No automatic migration, withdrawal, deposit or tier credit. |
| C05 | New installment profile receipt/admission | Enforce the correct profile/origin/amount rules end to end; an otherwise valid receipt from another profile cannot create eligibility. |

## Maturity after installments

The selected v5 rule resets the **entire remaining stake's age after every
amount change**. A top-up does not inherit the previous stake's age, and a
partial withdrawal also starts a new age for the remainder. The confirmed new
Gate/Token pair supplies the new native DAA; a caller timestamp cannot supply it.
An unchanged stake transition preserves that age. Eligible stake must exist
before the job genesis and be strictly older than 864,000 DAA at admission.
Full owner withdrawal remains available without waiting for reward maturity.

| ID | Boundary fixture | Required assertion |
| --- | --- | --- |
| M01 | 3,000 old tokens plus 4,000 newly confirmed tokens | All 7,000 begin their age at the top-up's confirmed pair DAA. No immediate eligible tier. |
| M02 | Mature 7,000 plus newly confirmed 7,000 | All 14,000 reset together. Neither tier inherits the old age; after the full wait there are two amount-derived tiers. |
| M03 | Existing job created before the increment; another job created afterward | The changed stake cannot answer the older job. The later job still requires the new full maturity wait. |
| M04 | Current DAA equals new birth + 864,000, then exceeds it by one | Equality is not final; admission requires strict native finality. |
| M05 | Reorg changes an increment's creation DAA, then restores it | Maturity follows the canonical pair's DAA; no historical-date or input substitution. Old frozen variants remain auditable. |
| M06 | Full withdrawal immediately after a below-tier deposit or increment | Withdrawal remains possible without waiting. |
| M07 | Mature 14,000 reduced by 7,000 | The remaining 7,000 reset to the reduction's accepted DAA; the original age cannot be reused. |

Amount-derived tiers are not a specification for multiple votes from one node.
Preserve the job's distinct-node and once-per-node admission rules; any weighting
change must be explicit, versioned and covered by additional consumer tests.

## Completion record

The implementing agents must record actual test commands/results for amount
parsing, canonical discovery, signer policy/journal, real-VM transactions,
executor/restart/reorg and install/update fixtures. Mark unexecuted maturity
cases as untested, not passed. A funded production recovery or deposit must never
be inferred from synthetic acceptance tests.
