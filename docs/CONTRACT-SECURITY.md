# Contract and wallet security boundaries

The supported answer protocol uses `contracts/attested/attested_stake.ag` and
`attested_payment.ag` with the exact generated programs and revisions in
`contracts/attested/provenance.json`. The executable exposes these sources via
`--contracts` and `--contract-source`. The stable creator job/pledge and pinned
upstream KCC20 token remain under `contracts/templates/jobs` and `contracts/vendor`.
They are not substitutes for an authenticated answer receipt.

## Financial protection

The creator's job pledge contains exactly 2,100 SOLUNI504E and refunds only to
its creator after the contract deadline. Native job/pledge/token carriers are
protected separately from sponsor-paid network fees. The separate payment pool
contains at most 300 KAS plus its 1 KAS refundable carrier. A current claim pays
exactly 1 KAS once per node key/job and preserves all immutable payment terms.

A node's canonical stake binds its key, network, exact pinned token profile,
amount and original native birth DAA. Its actual paired token input belongs to
the gate script and has no borrowing state. Stake continuation preserves the
entire amount and carrier; withdrawal returns the actual tokens and gate value
to the same owner. Node signatures require exactly 65 bytes and SIGHASH_ALL.

Answers require a real stake transition and create a same-family authenticated
receipt. A directly created lookalike receipt or caller-supplied timestamp cannot
satisfy its canonical genesis proof. Public receipt use preserves its state and
carrier; only node-authorized reclaim refunds that carrier. Reward claims require
an already published matching receipt and native original-birth maturity. Full
invariants and negative-test cases are in [JOB-GOVERNANCE-SECURITY.md](JOB-GOVERNANCE-SECURITY.md).

## Wallet and runtime

The separate local signer retains encrypted credentials and its own journal;
the worker holds a public descriptor. Updates preserve identity and complete
transaction/recovery data. Signer policy and actual VM/mass checks precede
publication. Input reservations prevent accidental local double-spends; uncertain
sends retain their exact signed transactions until accepted-chain evidence permits
reconciliation. Deleting a database entry is not financial recovery.

An operator key proves control of a stake, not who paid for its original tokens
or one-human uniqueness. The proof establishes the stake when the answer was
published, not current continued staking or API truth. Native DAA is the trusted
age coordinate; exact UTC and HTTP-fetch time are not established by this
contract. Each Governor must authenticate the receipt, check body/hash identity
and apply its own duplicate-vote rules.

## Validation and deployment

Local tests execute original generated scripts and pinned token programs, selected
native Kaspa isolation/context validators, conservation and mainnet mass rules
under synthetic UTXO/DAA context. [VALIDATION.md](VALIDATION.md) records completed
checks. These do not imply a funded mainnet confirmation, full DAG validation or
exhaustive absence of defects.

Existing deployed contracts cannot be rewritten by a binary update. Old releases
and records must remain available separately for deliberate recovery; current
software does not accept their output as a current answer proof or automatically
move funds. See [UPGRADE.md](UPGRADE.md) and [SIGNER.md](SIGNER.md).
