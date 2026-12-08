# Local StakeV5 / FiftyV2 evidence

Date:2026-12-02. Public deterministic fixture keys and synthetic UTXOs only.
No actual wallet credentials, funding, public signing/broadcast or deployment.

## Compiled programs

Actual pinned Argent compiler generated the submitted artifacts from the new AG
sources, including generated SIL and observed-application dependencies:

```
argentc build contracts/stake-v5/attested_stake.ag --out contracts/stake-v5/build
argentc build contracts/fifty-v2/contracts/oracle_fifty.ag --out contracts/fifty-v2/artifacts/job
argentc build contracts/fifty-v2/contracts/fifty_consumer.ag --out contracts/fifty-v2/artifacts/consumer
argentc build contracts/fifty-v2/contracts/closed_reader.ag --out contracts/fifty-v2/artifacts/reader
```

Compiler executable used:
`/var/orakel/.local/job-governance-tools/argent/target/debug/argentc`.
Pins and complete source/build checksums are recorded in each contract directory.
Stake source is byte-identical to the source actually imported by FiftyV2.

| Artifact | SHA256 |
| --- | --- |
| StakeV5 | `c91926f37be2415e14f9956379ec98fde9f60ab86d0817808415267701edbec9` |
| FiftyV2 Job | `d02d3cc82ffc572ca8fa52de4d23c1193c9dc9d9a1aac86b2929da924815e6fd` |
| Retained old StakeV4 | `71d696716bf2991fb95578d7d9c8e61d1099695b7be9ec99d554996f73d660fb` |

## Actual-program checks

```
cargo +1.94.0 test --offline --locked --test stake_v5_vm -- --nocapture
cargo +1.94.0 test --offline --locked --test fifty_v2_vm -- --nocapture
cargo +1.94.0 clippy --offline --locked --test stake_v5_vm --test fifty_v2_vm -- -D warnings
```

- StakeV5:4/4 passed. One-atom initial deposit;3500+1000+2500 SOLUNI
  installments; partial withdrawal leaving6999.99999999 SOLUNI; exact whole-age
  resets and stable original CovenantID/genesis amount; full native/token refunds;
  two contributed token inputs plus token change; invalid quantities/origin/input
  counts; payload-independent receipt recovery after a top-up AND full withdrawal.
- FiftyV2:6/6 passed in207.52s, including50 admissions with actual new stake/job
  programs, weighted median/SMT, exact atomic2-KAS rewards, owner and caller close,
  empty and nonempty final results, full terminal-anchor redemption and wrong-owner
  rejection. Contextual validation rejects admission before native maturity.
- Clippy above passed with warnings denied.

Stake builder outputs pass native operator `validate_prepared`, actual input
scripts, pinned isolation/header/populated checks, frozen storage/compute coverage,
value conservation and inclusion/relay fee checks. Prepared Fifty transactions
sign only after their fixed compute/storage commitments; the signed clone executes
all scripts and checks budget coverage. Local header/context validators exercise
finality, including early-context rejection. These are actual compiled-program
and local consensus checks, not a simulator or public-node acceptance claim.

Local logs (not release inputs): `.local/validation/stake-v5-vm.log`,
`.local/validation/fifty-v2-vm.log`, `.local/validation/stake-fifty-v2-clippy.log`.
The broader runtime/scanner/installer/CLI/recovery checks belong to the combined
integration review and are not inferred from these contract tests.

## Final compute / native relay-fee profile

The final V5 Stake budget is96, frozen before SIGALL. With this budget a further
full50-admission lifecycle passed in195.92s. All50 attestations and50 admissions
were measured on the actual compiled programs; observed maxima were:

| Entry | Measured maximum | Committed budget |
| --- | --- | --- |
| Stake attest (zero-birth initialization) |68 |96 |
| Stake advance |61 |96 |
| Stake receipt consume |31 |96 |
| Job admission |551 |768 |

These are measured maxima of the retained50-answer vectors, not a proof over all
possible future profiles or arbitrary payload sizes. Current FiftyV2 uses its
fixed-width EXACT64 payload; generic native stake operations retain their actual
VM/fee checks. Budget96 leaves28 units over the most expensive tested Stake entry.
Further entry-specific reduction was not needed for relay affordability.

Actual native Wallet/FeePolicy admission at positions1,25 and50 used three
ordinary same-node funding inputs, the fixed signed transaction and relay rate
100000 milli (=100 sompi per relay-mass unit). Each sample required exactly
**25,189,600 sompi =0.251896 KAS**, relay/normalized mass251896, and passed the
explicit50,000,000-sompi ceiling. The near-empty job pool at admission50 was
included. Other47 admissions retained real VM/budget/finality/reward checks;
they were not repeated through native wallet fee convergence. Their fixed-width
admission ABI supports the same fee estimate for these fixture shapes.

The observed relay-mass dimension dominates, so lowering Stake commitments from
128 to96 does not lower this fee. A25,000,000-sompi ceiling is189,600 sompi too low
for these three-funding-input samples. A50,000,000-sompi ceiling is a maximum
permission, not a flat fee: the actual samples charge25,189,600. Extra input
counts, profile/script sizes or network relay rates can change requirements;
explicit existing operator limits must not be silently raised.

Reproduce the opt-in synthetic profile:

```
ORACLE_STAKE_FEE_PROFILE=1 cargo +1.94.0 test --offline --locked --test fifty_v2_vm full_fifty_contract_job_with_atomic_consumer_refund -- --nocapture
```

Definitive log: `.local/validation/fifty-v2-compute-fees-sampled-final.log`;
structured summary: `.local/validation/fifty-v2-compute-fees-summary.json`.
Earlier `fifty-v2-compute-fees.log` attempts were interrupted and are not release
acceptance evidence. No AG source, compiled contract artifact or artifact pin
changed during this fee investigation.
