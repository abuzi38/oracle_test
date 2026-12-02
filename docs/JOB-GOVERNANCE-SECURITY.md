# Attested contract security checks

The current sources are `contracts/attested/attested_stake.ag` and
`attested_payment.ag`. Their exact generated artifacts, dependency revisions and
SHA-256 digests are recorded in `contracts/attested/provenance.json`. The executable
exposes those sources with `--contracts` and `--contract-source`.

The proof is an authenticated state transition, not trust in a node's payload:

- Canonical zero-header genesis reconstruction prevents an attacker from creating
  an apparently initialized gate or receipt with a fabricated original birth.
- Real pinned token inputs must belong to the same gate script, equal its exact
  amount, use the expected token identity/template/extension and disable borrowing.
- Initial gate/token inputs have indices 0/1 in the same transaction and equal
  actual native birth DAA. The first controlled spend records that value.
- Every stake continuation preserves node, network, token profile, amount and
  original birth. Early API answers cannot mature or reset the stake.
- An answer receipt shares the gate CovenantID and is authorized by the actual
  stake input. It binds job transaction ID, round and SHA-256 of the entire payload.
- Public receipt use preserves its state and full carrier; only the node's
  SIGHASH_ALL signature permits full-carrier reclaim to the node's P2PK.
- Reward claims require both the real live stake and a previously published
  authenticated receipt with matching fields and payload hash. Native absolute
  locktime enforces original birth plus 864,000 DAA. The payment successor preserves
  creation terms, records the original job transaction ID and changes exactly
  one unpaid node key to paid. Sponsor funding pays fees.
- Withdrawal returns the exact tokens and protected native values to their owner;
  it cannot simultaneously preserve the gate required for an answer or claim.

## Executed local evidence

`tests/attested_contract_vm.rs` passed ten test entries (including two independent
Merkle helper tests). It executes generated programs, the actual pinned token,
all input scripts, native conservation, mainnet mass rules and original selected
Kaspa isolation/context validators under synthetic UTXO/DAA context.

Cases include first and repeated early answers; preservation of original birth;
independent receipt use and repeated preservation; forged receipt and initialized
gate genesis; wrong node/job/network/hash/round/birth/amount; token identity,
carrier and ownership substitution; signatures and SIGHASH flags; absolute maturity
boundaries; protected withdrawal and receipt reclaim; two paid nodes, repeated
claims, absent receipt and a real receipt for another job; Merkle/root, budget,
reserve, deadline, recipient and payload manipulation.

These are offline compiler/VM/context tests. They do not establish current mainnet
UTXO existence, DAG finality, a funded migration, a live broadcast or exhaustive
absence of all possible defects. Consumer and production-builder tests separately
exercise the same generated contract artifacts.

## Consumer obligations

A Governor must pin the actual receipt program, authenticate canonical genesis
and compare the full expected node/network/job/round/hash/birth/amount fields.
It must bind the supplied API body to that hash and apply its own duplicate-vote
policy. A bare node signature, self-reported date, token amount in JSON, arbitrary
result output or current wallet balance is not this proof.

Native DAA is the trusted deposit-age coordinate, not exact UTC. The proof concerns
stake at answer publication, not HTTP fetch time, API correctness or continued
present-day staking. One key does not identify one human operator.
