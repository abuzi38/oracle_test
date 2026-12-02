# Immutable fifty-answer contract profile

The embedded artifacts and sources are copied byte-for-byte from
`/var/orakel/orakel-50-atomic-safe` and its pinned attested stake/KCC token
artifacts. `source-provenance.json` records that source project; `SHA256SUMS`
records this package's immutable inputs. Runtime artifact bundle verification
also validates the compiler interface/template fingerprints.

`contracts/` contains the reference job, pledge, consumer and closed reader;
`vendor/` contains the original stake source. `artifacts/` contains compiled
programs and their build records. The standalone stake/token JSON artifacts
are the actual existing stake and token programs.

The production adapter in `src/fifty/` constructs actual version1 native Kaspa
transactions from public live UTXO proofs. It never opens a wallet, creates a
private key, sends transactions or treats a synthetic fixture as a live job.
The immutable 101 KAS genesis consists of 100 KAS rewards and a 1 KAS data
anchor. A separate 1 KAS pledge holds exactly 210 SOLUNI tokens. Fees and token
change carriers are funded separately. Each admission atomically preserves
stake/token/receipt carriers, appends the original authenticated record and
pays exactly 2 KAS to that node. Duplicate admission is excluded by a 256-level
SMT. EXACT64 parsing and the weighted lower median never use floating point.

Fixed compute and contextual storage commitments are installed before signing.
The signed clone must pass every native VM script, budget coverage and mass
checks without modifying the submitted transaction. Node acceptance, public
network activation and confirmation remain separate checks.

Offline verification:

```
cargo +1.94.0 test --offline --locked --test fifty_vm
```

The tests exercise wallet and consumer authority, genesis/activation, receipt
publication, all 50 admissions, original stake maturity, duplicate exclusion,
median/SMT, exact node rewards and atomic refunds on synthetic UTXOs. They run
the actual pinned VM plus local isolation/header/populated checks, with public
fixture keys. They are not a live wallet/mempool/chain E2E test.

Wallet genesis publishes the raw canonical public manifest. Covenant authority
publishes `OR50\x01` followed by canonical JSON `{manifest, caller_id}`. Only
`manifest` is hashed by the immutable contract; caller metadata is authenticated
against the actual job script and canonical genesis ID. This avoids a circular
consumer-ID/manifest-hash dependency. Activation always publishes the raw
canonical manifest, as required by the job program.
