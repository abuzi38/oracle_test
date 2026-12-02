# Oracle Node 4 — 4.1.0-preview.2

This release supports only the pinned `oracle-fifty-atomic/2` job profile and
StakeV5. V4 stake, Fifty1 and old paid-job execution are removed. Wallet stake
operations default to V5; new manifests default to profile `/2`. Updating software
does not migrate or refund existing funds. Existing V5 wallet identity, signature history and reservations remain intact.

StakeV5 accepts any positive token amount and supports top-ups and partial or
full withdrawal. Every amount change restarts maturity for the entire remaining
stake. Each complete 7,000 SOLUNI504E grants one vote. Admission still requires
at least one tier, stake predating job genesis and strictly more than 864,000
DAA steps of maturity. Fifty2 computes the weighted lower median, admits at most
50 distinct nodes and pays exactly 2 KAS atomically for each accepted answer.
The applicant pledge remains exactly 210 SOLUNI504E.

Fifty2 allows the owner or authorized caller to reclaim its complete terminal
1-KAS anchor with separate fee funding. `--receipt-balance` and
`--receipt-reclaim TXID:INDEX` expose the authenticated 0.5-KAS receipt carrier,
including after stake withdrawal. It is refundable value, not a fee or reward.
Older immutable job contracts cannot gain a missing reclaim entry through an
update. New builders accept multiple ordinary KAS inputs and up to three token
inputs; a V5 top-up's existing locked token input counts toward that limit.

Closed jobs leave the active scanner set after the reorg window and outstanding
financial reservations. Indexed compressed history and durable evidence remain
available for public results and recovery. Confirmed descendants preserve
recovery of spent ancestors. The worker keeps bounded HTTPS/DNS/SSRF checks,
randomly freezes one successful representable source value before signing,
and retains independent input checks and durable isolated-signer journals.

New example worker/signer fee ceilings are 0.5 KAS per transaction. Existing
explicit limits remain unchanged and require deliberate coordinated updates.
A locally measured three-cash-input V5 admission used 0.251896 KAS; the ceiling
is not the amount charged. Wallet keys, encrypted credentials, host key,
machine-id and complete journals remain required recovery data. Stop writers
and preserve a consistent backup before updating; do not initialize a new wallet.

See [build and installation](BUILD.md), [upgrade instructions](UPGRADE.md),
[wallet protection](SIGNER.md), [all rules](../GRENZEN-UND-ABLAEUFE.md) and
[executed validation](../PRUEFERGEBNIS.md). Native VM, synthetic RPC and isolated
installer tests do not establish funded public-network confirmation or recovery
with production credentials. This release preparation does not install software
on an operator's machine or broadcast transactions.
