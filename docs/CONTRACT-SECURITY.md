# Contract and wallet security boundaries

Only the exact pinned programs in `contracts/stake-v5`, `contracts/fifty-v2` and `contracts/fifty-v3`
are supported. Their SHA256 inventories and compiler provenance are verified in
CI and release packages. A binary update does not modify deployed contracts.

StakeV5 binds the owner, canonical origin, real token amount and authenticated
native birth. Positive deposits, top-ups and withdrawals preserve token and KAS
conservation. Every amount change resets maturity for the entire remaining stake.
Admission requires at least 7,000 SOLUNI504E, birth before job genesis and strictly
more than 864,000 DAA maturity. Each full tier grants one median vote.

Fifty2 and Fifty3 accept at most 50 distinct node keys and pays exactly 2 KAS atomically for
each accepted answer. Its creator pledge is 210 SOLUNI504E. The owner or authorized
caller can reclaim the full terminal 1-KAS anchor with independent fee funding.
Authenticated answer receipts carry refundable 0.5 KAS, separate from rewards.
Reclaiming an unpaid receipt can prevent its use for admission.

Fifty3 preserves the requested Unix timestamp as committed metadata. The worker
and signer use trusted server time for scheduling; activation has no blockchain
timestamp lock. The chain does not attest that an API was queried at or after
that wall-clock time. Fifty2 retains its original median-time activation lock.
New jobs default to Fifty3; existing jobs retain their deployed profile.

The isolated signer reconstructs transactions, enforces caller/operation policy,
checks its own live inputs, SIGALL, VM execution, native mass and fee ceilings.
The worker has no private key. Persistent reservations, frozen source choices and
signed variants survive retries and reorgs. Old operations are not a fallback.
Historical journal names are retained to preserve V5 signature history.

An accepted node value proves contract eligibility and the frozen response, not
API truth or one-human uniqueness. The final result is the weighted lower median.
Local native VM and synthetic RPC tests do not establish funded public-network
confirmation or exhaustive correctness. See [upgrade and recovery](UPGRADE.md).
