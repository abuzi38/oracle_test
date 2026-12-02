# Node architecture

The accepted-chain scanner authenticates only Fifty2 job genesis and successors.
Native DAG context, cursor, original birth and reorg evidence are retained in
SQLite. Terminal jobs leave the active set only after the reorg window and all
financial reservations are resolved; compressed indexed results remain readable.

The worker fetches one to three bounded HTTPS sources, selects one successful
representable numeric answer with OS randomness and freezes the choice before
signing. Retries and reorg repair retain the same choice and signed variants.
The internal HTTP collection format carries transport settings, not a second
on-chain job or payment protocol.

Only StakeV5 proves eligibility. The isolated signer reconstructs transactions
from pinned artifacts, independently checks live inputs, SIGALL, VM, budgets and
fees and persists the exact signed result before releasing it. The worker
submits frozen bytes and reconciles uncertain outcomes against accepted-chain
evidence. Reservations never disappear because of an arbitrary timeout.

Public builders create/finalize Fifty2 transactions without private keys or
broadcasting. Observer mode uses an independent journal and no wallet. Financial
operator commands are explicit and use the same protected wallet. Installation,
configuration and updates never transfer funds.
