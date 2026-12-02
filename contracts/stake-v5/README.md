# StakeV5: real additive on-chain SOLUNI stake

This is a new compiled profile. Existing v4 programs are unchanged and remain
recoverable through their original withdrawal path. There is no automatic v4
migration or transfer of its original stake age to V5.

| Action | Token quantity | Whole-stake age |
| --- | --- | --- |
| Initial deposit | Any positive atom quantity | Actual confirmed deposit birth |
| Top-up | Existing total plus any positive addition | Entire total resets |
| Partial withdrawal | Positive quantity below current total | Entire remaining total resets |
| Full withdrawal | All locked tokens returned; Gate ends | No remaining stake |
| Answer / continuation | Preserved | Preserved |

Amounts use eight decimals. 3500 then3500 SOLUNI produces a real7000-SOLUNI locked
output; only after maturity does it have one eligible tier. Job weight is
`floor(totalAtoms/700000000000)`. A partial withdrawal may leave less than7000;
that remains withdrawable but has zero job weight. A zero remaining quantity uses
full withdrawal, not the partial entry.

Every quantity change sets fixed-width `birthDaa` to zero and `totalAtoms` to the
new quantity. At the next protected spend, zero birth MUST be bound to the equal,
positive native DAA scores of the new paired Gate/token outputs. Ordinary answers
then preserve that bound birth. Thus no new or remaining tokens obtain an older
age after an addition or partial withdrawal. The newly reset stake also must
predate a new job's anchor. Maturity is864000 DAA steps plus the separately
validated strict job/finality boundaries, not an exact UTC-day promise.

Immutable `genesisAtoms`, owner/network and KCC profile plus recorded authorizing
outpoint reconstruct canonical initial Gate output0 and its native CovenantID.
`genesisAtoms` is independent of current `totalAtoms`. Gate stays1 KAS and its
CovenantID survives top-ups/partial withdrawal. Its mutable script hash changes;
locked token output1 always belongs to that new Gate script hash.

The pinned KCC contract permits at most3 token inputs. Initial deposit combines
up to3 owned token outputs. Top-up already spends the locked token, so it can add
at most2 owned token outputs. Fragmented larger holdings need earlier ordinary
token consolidation. Do not silently drop fragments or report their wallet sum
as already staked.

Ordinary same-key KAS inputs pay fees and any separate token change/partial-return
carrier. Gate and existing locked token carriers are preserved; top-up additionally
preserves the sum of contributing token input carriers. Full withdrawal returns
the entire token carrier and Gate1 KAS. Positive sub-1-KAS token carriers work.
The current native builder emits1-KAS carriers for separate token change/partial
return and needs at least10000 sompi ordinary KAS change beyond its measured fee.

Each answer creates a separate0.5-KAS receipt. Its full carrier can be reclaimed
using the node's SIGALL plus canonical receipt state/origin, independently of
whether its answer was JSON, EXACT64, or another valid payload. It also remains
recoverable after a quantity change or full stake withdrawal. It cannot provide
old age to an adjusted current Gate: FiftyV2 checks matching quantities/births.
Full stake withdrawal does not itself gather every receipt; receipt recovery is a
separate explicit transaction with ordinary fee funding.

Sources: `attested_stake.ag`. Actual Argent build: `build/`. Source/artifact hashes
and pinned toolchain records are in provenance and SHA256SUMS. Synthetic real VM
and local consensus validators are used; no live funding or public acceptance is
claimed. Rust API: `src/stake_v5.rs`, `src/stake_v5/builder.rs`.
