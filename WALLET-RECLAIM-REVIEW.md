# Wallet and receipt recovery review

This review covers Oracle Node `4.1.0-preview.1`. The implementation and synthetic
validation do not establish that an installed service, production wallet or
funded output was changed.

## Explicit receipt operations

`--receipt-balance` discovers receipt-state hints from this wallet's
durable public evidence journal and archived Fifty variants, reconstructs the matching pinned v4 or v5 receipt program and canonical
stake genesis, and reads matching current UTXOs from the synchronized mainnet
RPC. It includes the preserved receipt successor after a Fifty admission. It
reports the actual carrier sum, selected receipt outpoints, current reservations,
the configured fee ceiling and the fact that separate ordinary KAS funding is
needed. This is not a full external scan of an imported wallet's entire history.

`--receipt-reclaim TXID:INDEX` is an explicit financial operator action for one
such live receipt. It returns the complete **0.5 KAS carrier** to the same owner;
the carrier is not a fee. Separate same-owner ordinary KAS inputs pay the measured
network/relay fee. The output reports that fee in sompi. The operation retains
the wallet's existing operator lock, durable outbox, exact-input reservations,
manual retry and fee-only same-input replacement discipline. It never silently
substitutes a different receipt. A proven accepted retry reports confirmation
without sending again.

Reclaim spends the answer-proof UTXO and can prevent an unpaid reward claim.
Check the job's payment state before selecting a proof for recovery. A stake
withdrawal returns the stake pair and does **not** automatically reclaim receipt
carriers. The historical answer transaction remains in transaction history.

Both commands use the existing configuration and wallet identity:

```sh
oracle-node --config /absolute/path/config.json --receipt-balance
# Explicit owner-authorized recovery, after checking the selected proof:
sudo oracle-node --config /absolute/path/config.json --receipt-reclaim TXID:INDEX
```

Managed signing requires the existing root-authorized administrative operation;
the worker cannot reclaim carriers on its own. No new private-key interface or
arbitrary digest signing is exposed.

## Explicit v5 stake profile

The default stake commands retain v4 behavior. Installments require an explicit
profile; they never reinterpret, migrate or merge an existing v4 stake:

```sh
sudo oracle-node --config /absolute/path/config.json --stake-profile v5 --stake-deposit 3000
sudo oracle-node --config /absolute/path/config.json --stake-profile v5 --stake-topup 4000
sudo oracle-node --config /absolute/path/config.json --stake-profile v5 --stake-withdraw-amount 6999
sudo oracle-node --config /absolute/path/config.json --stake-profile v5 --stake-withdraw
```

These are financial operator commands; managed installations require the same
root-authorized signer access as existing stake commands. An initial v5 stake
can contain one atom (`0.00000001` SOLUNI). Initial 3,000 plus 4,000 reaches one
amount-derived tier; 14,000 reaches two. Eligibility still requires maturity and
the correct job profile. Every top-up or partial withdrawal resets the entire
remaining stake's age to the newly accepted pair's native DAA. Full withdrawal
is possible below 7,000 and does not wait for reward maturity.

V5 discovery reconstructs pinned Gate/Token programs and canonical origin from
public durable `stake_state` hints, then checks the exact live same-transaction
outputs 0/1, matching positive DAA, owner/network, exact gate carrier and positive
token carrier. Confirmed attempts are durably marked before their outputs can be
consumed by the next explicit operation. Unresolved actions block a different
independent action; explicit retries retain their frozen financial inputs and
can use only the existing fee-replacement procedure. Repricing never substitutes
other tokens or fee funding.

## EXACT64 correction and security boundary

The former `attested-reclaim` builder demanded a legacy JSON `ProofEnvelope`.
Fifty answers use EXACT64 instead, despite producing a valid receipt in the same
pinned v4 stake family. Recovery now accepts an independently reconstructed
public receipt state: owner/network, immutable stake amount and genesis author,
original birth, job ID, answer hash and round. It does not parse the opaque answer
as legacy JSON or reinterpret it as evidence of reward eligibility.

Before a reclaim signature can be released, validation requires the exact pinned
receipt script, canonical stake CovenantID, same signer owner/mainnet, positive
confirmed input DAA, exact carrier, non-coinbase input and independent live UTXO
proofs. Ordinary fee inputs and change belong to the same owner. The final native
VM and fee/mass validators check the signed bytes. The signer commits the receipt
outpoint and reconstructed immutable state semantically, preventing a second
meaning for the same recovery action. Existing legacy JSON receipts remain
supported.

Fifty activation/first-receipt DAA repair also accepts the new ordered extra
ordinary funding inputs. It compares all old/new outpoints, amounts, scripts and
covenant identities exactly; only independently verified acceptance DAA metadata
can change. Removing/reordering/substituting a funding input cannot release a
repair signature. No-extra activation semantic hashes retain their previous
format for existing journal compatibility.

## Actual wallet limits and operational dependencies

| Constraint | Meaning and classification |
| --- | --- |
| Fee ceiling | Fresh templates specify 50,000,000 sompi (0.5 KAS); the absent-setting fallback remains 25,000,000 sompi (0.25 KAS). Existing explicit worker and root-owned signer limits remain unchanged and must be reviewed together. A larger network fee fails safely instead of spending more. |
| Ordinary funding | Baseline operator funding selection uses at most `max_funding_inputs`, default 20. These are same-key, non-covenant, non-coinbase KAS outputs. Tokens and protected carriers cannot substitute for them. |
| KCC token input count | The pinned KCC contract supports at most three token inputs. Initial v4 registration can consume three. A top-up that also consumes the locked token input has only two additional token-input slots. A larger aggregate wallet balance is not proof that the required amount fits these slots. Raising a configuration number cannot change this contract rule. |
| Existing v4 stake | Baseline v4 deposit requires at least 7,000 SOLUNI and refuses a second live stake. These are v4 protocol rules, not the new installment feature. Never work around them by deleting journals or generating another wallet. |
| Decimal amounts | Amounts use eight decimals and exact integer atoms, with the token contract's signed 64-bit positive amount bound. No floating-point rounding is allowed. |
| Token discovery | Deposit depends on a complete Kasvio or Kascov snapshot and verifies every relevant output against local RPC. An unavailable/incomplete snapshot can block deposit despite visible explorer tokens. Withdrawal/reclaim of known canonical outputs does not need a fresh external token-balance snapshot. |
| Reservations | An unresolved action keeps its exact inputs reserved, including ambiguous submission results. Restart or another explicit command does not make those funds independently spendable. |
| Managed installation | Preserve encrypted credentials, public descriptor, original machine ID, matching systemd host key and complete signer/worker journals, including WAL/SHM and archived variants. Update guards intentionally reject legacy journals and unrecognized profiles. |
| Evidence retention | Public state/origin and signed transaction evidence survive delivery-row garbage collection. The separate default 32 MiB evidence budget fails safely when full; do not delete recovery evidence to bypass it. |
| Wallet history | Local journal hints are not a complete recovery index after state loss. The CLI must say so; an empty journal cannot prove that no refundable receipts exist. |
| Rewards | A refundable carrier is separate from the 2 KAS Fifty reward. Receipt reclaim is not a reward claim and does not guarantee one. Distinct-node, once-per-node, canonical job, maturity, fee funding and valid live proofs still apply. |

The formerly enforced 1-KAS minimum on the token carrier was a reader bug,
corrected in preview.3. The gate remains exactly 1 KAS; a positive token carrier
such as 70,040,020 sompi is valid and must be preserved/refunded appropriately.

## Validation and integration record

- Real synthetic VM lifecycle creates a Fifty EXACT64 receipt, admits it for the
  exact 2 KAS reward, then reclaims the preserved receipt successor. It verifies
  the exact 0.5 KAS owner refund and separate fee change with the public native
  prepared/input validators. Wrong owner, canonical origin, CovenantID, answer
  hash and fee ceiling are rejected. This test passed after the correction.
- Targeted operator tests cover receipt discovery, independent stake withdrawal,
  explicit reclaim, displayed fee and accepted retry without double submission.
  Targeted signer tests cover metadata repair with extra funding and financial
  input substitution rejection. Their final results are reported with the
  implementation handoff, not inferred from compilation.
- V5/Fifty2 uses its own pinned state, origin reconstruction, administrative
  signing operation and receipt validation. The generic receipt CLI dispatches
  by the authenticated discovered profile. The v5 native VM tests additionally
  check reclaim after the independent full stake withdrawal and reject a
  substituted current identity for the historical receipt identity. V4 state is
  never interpreted under the v5 contract. No deployment has happened.

All described execution tests use synthetic wallets and mock chain data; no real
wallet, production signer or funded broadcast was used.

Final targeted results:

- `cargo test --offline --locked --test stake_commands`: 13/13 passed, including
  one-atom v5 recovery, 3,000+4,000 increments, partial/full withdrawal,
  conservative reorg demotion, lost branch rejection and canonical branch return.
- `cargo test --offline --locked --lib signer::journal::tests`: 8/8 passed,
  including ordered extra-funding DAA repair and substitution rejection.
- `cargo test --offline --locked --lib signer::policy::tests`: 5/5 passed,
  including worker denial for every v5 financial operation and receipt reclaim.
- Native Fifty lifecycle/multiple ordinary funding/reclaim test: passed in
  41.70 seconds. All three activation/receipt/admission cases use an individually
  insufficient primary input plus owned extra funding; duplicates, foreign
  funding, covenant inputs, nonzero extra fee and fee ceiling violations reject.
- `python3 tests/manage-signer-upgrade.py`: 15/15 isolated checks passed with
  byte-identical retained files. Current v4/v5 public configuration is accepted;
  legacy/wrong application IDs, old sibling journals, legacy registration and
  symlinks remain rejected.

Reorg evidence is conservative: a consumed confirmed ancestor can be re-proved
by a frozen, transaction-ID-validated descendant with an independently live
accepted output. No live descendant or archival confirmation means no acceptance
is invented. A lost branch with an unresolved different financial action fails
without a new send; returning the canonical branch restores progress. Metadata
changes to frozen inputs never authorize substituting another financial input.

The final GC regression also passed (13/13 wallet tests, 2.45 seconds): final v5
wallet rows are genuinely pruned, the RPC is switched to the historical 3,000
pair and then the 7,000 top-up pair, and both are independently rediscovered
from durable evidence; returning the full-withdrawal branch reports no stake.
A pruned legacy receipt wallet row remains discoverable and reclaimable after
independent stake withdrawal. Delivery garbage collection no longer erases these
recovery hints. The evidence itself never substitutes for live RPC authority.

Release installer audit: `tests/install-layout.sh` passed all 16 isolated cases,
including a worker ceiling of 50,000,000 with a signer ceiling of 25,000,000.
That mismatch now fails before executable staging and preserves byte-identical
node/signer executables, both configurations, wallet, worker and signer journals,
and a synthetic encrypted credential. The installer does not raise an existing
signer limit, rewrite its policy or regenerate a credential. Both services must
still be stopped throughout an update because executable replacement is atomic
per file. The separate 15 public update-guard checks also passed again.
