# Additive stake: earlier design research and selected whole-reset policy

> Decision resolved: the human selected **whole-stake age reset after every increase
> and every partial withdrawal**. Full withdrawal terminates the stake. The
> implementation is the separately compiled StakeV5/FiftyV2 profile documented in
> `contracts/stake-v5/README.md`. The options below are retained as historical
> design research; references to a pending maturity decision are superseded.

Status: historical design research, superseded by the compiled implementation and
`contracts/stake-v5/VALIDATION.md`. Maturity is decided as stated above. No funds
were moved or programs published. Existing v4 and Fifty artifacts remain unchanged.

## Required behavior and compatibility boundary

Any positive integral amount of SOLUNI atoms can be deposited; eight decimals mean
one atom is 0.00000001 SOLUNI. Each confirmed top-up adds to one real on-chain
locked total for the same owner. Displayed total tier is
`floor(totalAtoms / 700000000000)`. A job's qualified tier can be smaller if some
amount is immature or postdates that job's anchor. Withdraw must work for every
positive total, including amounts below 7000 SOLUNI and sub-1-KAS token carriers.
No quantity of new tokens may receive a proof of an earlier deposit date.

The current v4 contract authenticates an immutable `lockedAtoms`; its entries
preserve that quantity. Fifty imports the exact compiled `AttestedStake::Stake`
program, observes its Gate and Receipt, and uses the single original birth for
both `birth < jobAnchor` and maturity. Reader changes or off-chain wallet totals
cannot add a new stake program to that existing job program.

Use a new StakeV5 program/profile and a separately compiled FiftyV2 profile.
Continue reading, answering and withdrawing v4 using the existing adapter. No
in-place v4 upgrade, identity reuse across versions, age transfer from withdrawn
v4 to V5, or migration of already funded old Fifty jobs is claimed.

## Shared immutable identity, backing and accounting

The new immutable constructor fields include node key, network, exact pinned
KCC token/template/decimals/extension, and positive `genesisAtoms`. Mutable
quantities and counters use fixed-width byte arrays with checked integer decoding
so the canonical initial redeem script can be reconstructed after changes.

Canonical genesis is Gate output0 at exactly 1 KAS, authorized by the recorded
ordinary input outpoint, with profile-specific initial mutable state. Reconstruct
its exact script and native keyed-BLAKE2b CovenantID in EVERY protected entry,
including Receipt consumption. Do not copy the v4 header's numeric offsets: a
new compiler output needs newly derived offsets and byte-for-byte regression
checks. Native CovenantID must be independently reconstructed by the builder and
reader. Top-ups preserve this Gate CovenantID with an authorized continuation;
the Gate script hash changes with state. Token output1 belongs to that new Gate
script hash, with the original immutable KCC token CovenantID.

Canonical initial state can contain `genesisAtoms` as the first pending deposit,
with zero birth sentinel, rather than requiring an empty Gate activation. This
allows an initial positive deposit in one transaction. Other mutable fields have
known canonical zero/empty values. Subsequent transitions authenticate that
initial state using immutable `genesisAtoms`, never by trusting current total.

Protected inputs: Gate0 and locked token1, paired output indexes0/1 from the same
transaction; same positive actual native input DAA scores when resolving a new
pending deposit. Additional owner token inputs must validate against the exact
KCC template and node owner. Gate authorization requires node Schnorr SIGALL.
Independent token execution enforces token conservation and delegate policy.
Contract arithmetic independently proves `nextTotal = oldTotal + addedAtoms`,
`addedAtoms > 0`, and exact locked output token quantity. Check bounds BEFORE sum,
subtraction, indexing and conversion; total must fit the pinned token's signed
integer domain. Enforce all token input/output counts, ownership and designated
indices, and reject duplicate outpoints.

The locked token native carrier is preserved or increased; for a top-up it is at
least the sum of all contributing token input carriers. Gate remains exactly
1 KAS. Ordinary funding pays transaction fees and any separate token change
carrier. Full withdrawal returns all tokens and their native carrier to the node,
returns the Gate's full 1 KAS, and terminates the Gate. There is no partial
withdrawal in this first design. This monotone-total, full-close-only rule is
essential for using previously authenticated receipts after top-ups.

Keep the current positive-carrier rule. Real v4 evidence for 70,040,020 sompi was
independently reconstructed against public outputs; synthetic actual VM/native
validator roundtrips passed direct withdrawal and withdrawal after an answer.
Nothing in the new design requires a 1-KAS minimum on a KCC token carrier.

## Actual time primitive, not a caller's observed clock

Pinned SilverScript lowers `require(tx.daa >= threshold)` to range checks and
`OpCheckLockTimeVerify` (compiler `compile/statement.rs`,
`compile_require_tx_daa_statement`). It is a locktime assertion, not a readable
actual current DAA clock. `OpTxInputDaaScore(i)` supplies the actual spent output's
native birth. `OpTxLockTime()` can read the transaction's declared lower bound L.
The header validator requires current contextual DAA > L, and CLTV prevents
bypassing the lock with the protected input's final sequence.

For compatibility with the current Fifty strict boundary, define M=864000 and
prove counted birth b with `L >= b+M+1`, `require(tx.daa >= b+M+1)`, and contextual
current DAA > L. Require all DAA lock operands below `LOCK_TIME_THRESHOLD`, positive
births, no overflow, and non-final protected sequences. Never claim script-only
execution validates actual contextual maturity. Boundaries, timestamp-domain
confusion, all-final-sequence mutation and contextual rejection require tests.

The owner can choose an earlier valid L and conservatively obtain a smaller
qualified amount. Define weight relative to this signed, declared lower bound
and require the proof to include the WHOLE qualifying set for that bound; do not
accept an arbitrary subset or caller-provided weight. The native builder uses a
confirmed DAA snapshot and chooses L to include every currently supportable
pre-anchor tranche. Exact wall-clock maximum weight is not observable in this
VM without an additional trusted/time-proof mechanism.

## Option A: reset the whole stake on every addition

State has total and one birth. Each top-up sets birth0, resolved from the actual
new paired Gate/token output at the next spend. Every other continuation binds
that zero once and preserves the resulting birth. This is the simplest fully
on-chain implementation, but every addition restarts maturity for the full
stake, and new birth can exclude the stake from already anchored jobs. It is an
option pending the human's answer, not the selected design.

## Option B: bounded two-bucket conservative maturity

State: `eligibleAtoms, eligibleBirth, pendingAtoms, pendingBirth`, with total as
their checked sum. A positive eligible bucket has a positive birth and has passed
its maturity lock before promotion. Zero eligible atoms imply zero eligible birth.
Zero pending atoms imply zero pending birth. Positive pending with birth0 is a
sentinel for the immediately preceding deposit outputs only.

At EVERY continuing entry, first resolve positive pending/birth0 from the shared
positive actual Gate/token input birth. This includes top-up, normalize, attest
and advance. Repeated answers must never restart pending age. Only a genuinely
new top-up can create a new pending zero sentinel.

A promotion proves pending maturity using CLTV, then computes:

```
eligibleAtoms' = eligibleAtoms + pendingAtoms
eligibleBirth' = max(eligibleBirth, pendingBirth)
pendingAtoms' = 0
pendingBirth' = 0
```

All eligible tokens are at least as old as the conservative latest birth, and
that latest birth has already matured. Thus already mature value does not incur
a new waiting period. Promotion may occur during a signed normalize transaction
or before a top-up. A top-up with promotion places ONLY the new amount into a new
pending bucket. Without promotion, existing pending plus the added amount becomes
the new pending bucket, and the pending bucket's age resets. That behavior may
also delay actually mature pending tokens if the owner elects not to prove their
maturity; the contract can prevent premature credit but cannot force the owner
to choose the most current locktime. The native builder should promote whenever
its confirmed context permits. Reset of remaining pending age needs explicit
product acceptance.

For job anchor a and signed DAA bound L:

```
qualifies(amount, birth) = amount>0 && 0<birth<a && birth+M+1<=L
qualifiedAtoms = sum(amount of EVERY qualifying bucket)
weight = floor(qualifiedAtoms / 700000000000)
```

Run the corresponding CLTV assertions for every counted bucket. Sum atoms before
dividing: 3500+3500 eligible SOLUNI is one tier, not two zero-tier results. Never
use total rather than qualified amount in the weighted median.

### Exact limitation of two buckets

This preserves maturity availability, not every original age or historical job
eligibility. Example: eligible E at birth10,000,000; pending P at11,000,000;
job anchor10,500,000. E qualified for the job. After P matures, merging sets the
eligible birth to11,000,000; the conservative merged bucket no longer qualifies
for that old job. Retaining birth10,000,000 for E+P would falsely backdate P.

Two fixed buckets cannot encode the exact prefix sum at arbitrarily many old
anchors after arbitrarily many distinct additions. Keeping a fixed initial base
and resetting all later additions also fails the promise to preserve every later
mature tranche. Label this option as conservative loss of historical eligibility;
do not call it exact preserved age.

## Option C: bounded on-chain commitment to exact deposit history

For exact age and historical anchors, store a bounded authenticated accumulator,
not a complete per-lot list in the Gate. An append-only indexed Merkle tree is the
most direct candidate because this project already contains a fixed-depth SMT
implementation/proofs. An MMR is also possible but requires another verifier.
The tree commitment is constant-size on chain; public deposit history and proof
material grow off chain. That data-availability/maintenance cost is real.
Append data and proof updates must be reconstructible from public transaction
witnesses/state and confirmed output births; the scanner archives/replays them.
Losing an index must remain recoverable by chain replay. History availability
must never become a prerequisite for the full owner withdrawal entry.

Suggested state:

- immutable fields above;
- `historyRoot`, `historyCount`, `finalizedAtoms`, `lastBirth`;
- `pendingAtoms` for the latest unfinalized deposit;
- receipt role and job/answer fields, plus checked revision if needed.

Canonical initial root is the domain-separated empty root, count/finalizedAtoms/
lastBirth zero, pendingAtoms=genesisAtoms. Use fixed-depth indexed leaves with
checked bounded count, not a dynamic unbounded on-chain array. Domain-separated
leaf i contains `{i,birth_i,amount_i,cumulative_i}`; absence and internal nodes use
different hash domains. Births are nondecreasing; same-DAA additions are allowed.
Amounts are positive; cumulative sums strictly increase and fit the token range.

### Append/finalize invariant

A top-up first finalizes any old pending deposit using actual shared Gate/token
input DAA b. A no-top-up continuation also finalizes pending before emitting the
next Gate. Verify b>0 and b>=lastBirth. Prove the next indexed leaf is empty and
derive the next root by replacing only that empty leaf along the SAME verified
Merkle path with a leaf containing b, pendingAtoms and
`finalizedAtoms+pendingAtoms`; no other leaf may change. Count increases by one; finalizedAtoms and lastBirth
update consistently. Subsequent ordinary continuations do not append another
copy. Top-up then sets pendingAtoms=addedAtoms for the newly created paired
outputs. Without a new deposit, pendingAtoms becomes zero.

Every deposit therefore has its actual creation DAA, even if normalization is
much later. Finalization must occur before spending away the outputs that carry
that birth metadata. Never use an unrelated sponsor input or declared observed
DAA. Unconfirmed zero-DAA chains fail closed. No mutable birth is carried across
multiple output generations without binding it first.

A spend with pending=0 may change no history fields unless it is an authorized
append; append-only induction plus canonical genesis authenticates all leaves.
Include count/total/root consistency and terminal-leaf proofs; matching a root
alone does not prove that the claimed history sum equals locked tokens.

### Prefix proof and job admission

First finalize pending in the answer-preparation transaction, so the Gate used
for admission has pending0 and the complete then-current total in the root. Let
`cutoff = min(jobAnchor-1, L-M-1)` after proving both subtractions are in range.
A prefix witness identifies the largest index k with birth<=cutoff:

- membership of leaf k, including cumulative_k;
- membership of k+1 with birth>cutoff, or authenticated k==historyCount-1;
- empty-prefix case uses first-leaf membership with birth>cutoff, or empty root;
- adjacent indices and authenticated count prohibit skipping intervening leaves.

Nondecreasing births established by every append make this a complete prefix.
`qualifiedAtoms=cumulative_k` or0; weight is its floor in 7000-SOLUNI units.
Require qualifiedAtoms<=finalizedAtoms==current locked token amount. Assert CLTV
for the last qualifying birth. Verify the proof against the CURRENT authenticated
Gate root, not an arbitrary supplied root. Equal-birth leaves cannot be omitted:
the next-leaf birth must be strictly greater than cutoff.

Two membership proofs are bounded (candidate depth32 or64; the implemented depth
and entry/witness/compute budget must be measured). Depth64 covers the signed
count domain but adds proof cost. The compiler has bounded loops and existing
SMT precedent; a prototype is required before selecting a proof depth or claiming
relay feasibility. Existing 256-level Fifty proofs prove tooling availability,
not the new combined transaction's mass budget.

### Old receipts after a top-up

A valid receipt can keep its answer/node/job/round binding after a top-up. Both
receipt and current Gate must authenticate the same canonical StakeV5 CovenantID,
immutable owner/network/token policy, and exact receipt-construction rules. A
receipt must only be creatable by the valid Gate attestation entry; direct forged
Receipt genesis must fail canonical origin authentication. Reclaim and consume
must not create or alter receipts freely.

Do not require its historical root/total to equal the fresh Gate root/total.
The no-partial-withdraw, monotone-total rule means previously locked receipt
quantity remains backed while that same Gate is live. Full withdrawal removes
the Gate, so an old receipt alone cannot earn a new admission. FiftyV2 must observe
and execute the live Gate plus receipt; seeing a matching CID string is not proof.

Recommended exact-amount variant: Receipt authenticates the answer; admission
independently verifies a fresh prefix proof against current Gate history and
computes qualifiedAtoms. This preserves old answers and exact old tranche ages
without freezing their weight to an old receipt root. A simpler frozen-weight
receipt can also be safe if fresh Gate total covers its attested qualified amount,
but may underweight later eligible deposits; it is a separate disclosed policy.

This works because no partial withdrawal/reassignment is permitted. Adding such
entries later would require receipt revocation/epoch rules or a new proof of
remaining backing. Never weaken the monotonicity assumption silently.

## Shared transaction/ABI proposal (not a frozen wire contract)

Entries: initial register, `topup`, optional explicit `normalize`, `attest`,
`advance` for job composition, full `withdraw`, receipt `consume` and `reclaim`.
For live continuations keep Gate/token at input/output0/1; full withdrawal
terminates them and uses the separately verified token-return/Gate-refund layout.
Admission uses Job2 and Receipt3 and reward4 as in the existing adapter where feasible. Additional top-up owned-token inputs
are entry-specific, not spliced into the admission layout. Start with at most
three contributed owned token UTXOs, matching the existing tested register input
policy, and increase only after real KCC/delegate/VM/mass tests. Existing locked
token plus three contributions is a distinct four-token-input case that must be
compiled and tested; three-register-input success does not prove that case.

Proposed public DTOs use profile string, checked decimal-string atoms/DAA/counters,
Gate/token live RPC proofs, canonical genesis author, node/network identity,
ordinary funding proofs, operator fee ceiling, and the selected policy's state
and proof fields. Signer reconstructs scripts and balances from the pinned
profile; worker-supplied state, weight, current DAA or signer-returned labels are
not trusted to grant age or ownership. Freeze exact structs only after policy
selection and compile/VM proof.

FiftyV2 must have separate payload/hash/profile domains, genesis constructors,
manifest profile and record schema. For two buckets, publish both amounts/births
and contract-computed qualifiedAtoms; for history, publish root/count, cutoff,
qualifiedAtoms and the existing node/stake/value data as needed for independent
closed-record verification. Median weight is the verified qualified amount's
floor, not declared total. Keep per-node duplicate exclusion and atomic2-KAS
reward. Old closed-record readers remain version-specific.

## Tools, candidate files and evidence required before shipping

Local pinned argentc is executable at
`/var/orakel/.local/job-governance-tools/argent/target/debug/argentc`.
Its source revision is `9a9f4b107116d0b259fae629f200fa3b663e7e9d`; lockfile SHA256
is `613540ed07332b2343b65ad6892851b14213b33227eb5f7c21b8166f7ae74af6`, matching
`tools/check-job-governance.sh`. SilverScript pin is
`3ed973335b59269293564805cc2c58a14595ec03`, Kaspa
`a41a333b08848f41bf737b72592e463a6011b8ac`. No compiler upgrade is currently shown
necessary. Existing published v4/Fifty bytecode must not be overwritten.

Candidate new files after the user's maturity decision: `contracts/stake_v5/`,
`contracts/fifty_v2/`, `src/stake_v5/{state,history,builder}.rs`,
`src/fifty_v2/` adapter and versioned tests. Runtime and signer integration have
separate design ownership. A wallet-side staging balance may help select inputs
but is not an on-chain stake total, age proof, or compatibility mechanism.

Required synthetic real-program tests include: sub7000 initial deposit; many
partial additions crossing multiple tiers; actual input birth binding on every
continuation; young additions versus mature old value; before/equal/after job
anchor and maturity boundaries; equal-DAA deposits; full refund including tiny
positive carriers; fragmented contributions/change/relay fees; authenticated
history append and empty/terminal/prefix proofs; forged direct mature/receipt
genesis; wrong origin/root/index/next-leaf/cumulative sum; stale receipts after
additions; receipt without live Gate after full withdrawal; duplicate admission;
median/reward conservation; signed frozen budgets/mass; actual contextual
finality. Old v4 recovery and old Fifty regression suites remain release gates.

Decision needed: whole reset, conservative two-bucket semantics (including the
historical-anchor limitation and pending reset), or exact history commitment.
The last option preserves exact tranche ages at additional proof and indexing
cost. None of these alternatives has been compiled or VM-validated in this task.
