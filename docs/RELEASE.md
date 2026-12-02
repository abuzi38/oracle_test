# Oracle Node 4 — 4.0.0-preview.2

This release introduces the atomic Fifty job profile
`oracle-fifty-atomic/1`. A job commits its query time and one to three JSON API
sources. The node collects exact numeric results through the existing bounded
HTTPS transport, randomly selects one successful representable source value,
and durably freezes the responses and selection before signing.

Each job admits at most 50 distinct node keys. Every accepted answer pays
exactly **2 KAS** to its authenticated node in the same transaction. The reward
pool starts at 100 KAS, with a separate 1 KAS job anchor and an exact
210 SOLUNI504E applicant pledge. Fees use separate funding; they do not reduce
the fixed node reward. The contract computes the weighted lower median, with
one vote per complete 7,000 SOLUNI504E of stake.

An eligible node stake contains at least 7,000 SOLUNI504E, predates the job
genesis and is strictly older than 864,000 DAA steps. The builder also waits
until its maturity locktime is final. A current v4 stake retains its identity,
amount and original birth. Older incompatible contracts, including Preview12,
require a separately planned transition; installing software does not migrate
funds or make those contracts compatible.

The worker retains the accepted-chain scanner, bounded HTTP checks and separate
local signer. The signer reconstructs pinned contracts, checks live inputs,
wallet identity, SIGALL, fixed payouts and measured fees, and persists signed
responses before releasing them. Pending activation and first-receipt DAA
repairs preserve the exact financial inputs and archived signed variants.
The external-wallet builder creates and finalizes transactions without
broadcasting. A separate observer can publish verified public job heads without
a wallet or signer access.

Wallet keys, encrypted credentials, host key, machine-id and complete journals
remain recovery data. Compatible updates preserve them. Fresh-installation fee
ceilings default to 0.25 KAS per transaction; existing explicit ceilings remain
in force. The authenticated receipt's 0.5 KAS carrier is separate refundable
value and is not part of the node reward or transaction fee.

See [build and installation](BUILD.md), [upgrade instructions](UPGRADE.md),
[wallet protection](SIGNER.md), [public observer](FIFTY-OBSERVER.md), and
[executed validation](FIFTY-VALIDATION.md). Native VM, synthetic RPC, installer
and local executor tests do not establish a funded mainnet confirmation, real
KasWare signing or recovery with a production encrypted credential.
