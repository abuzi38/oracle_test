# Operating limits

- Only Kaspa mainnet, StakeV5 and `oracle-fifty-atomic/2` are supported.
- Eligible stake: at least 7,000 SOLUNI504E, created before job genesis and strictly
  more than 864,000 DAA steps old. Each complete 7,000 tokens grants one vote.
- Every top-up or partial withdrawal resets maturity for the entire remaining stake.
- Jobs accept at most 50 distinct nodes and pay 2 KAS per accepted answer.
- Jobs use one to three HTTPS JSON sources. One successful representable value is
  selected with OS randomness and durably frozen before signing.
- Numeric values support 64 significant digits and adjusted exponents from
  -1,000,000 through +1,000,000. The contract computes the weighted lower median.
- Job count, total database/archive size and cumulative financial history have no
  application cap by default. Storage grows with retained work and available disk.
  Optional aggregate `storage.max_*` budgets accept a positive limit; `0` disables
  that budget. Explicit existing limits are retained during updates.
- Per-record size, source responses, scan batches and concurrency remain bounded.
  Jobs are processed in indexed pages. `workers` limits simultaneous unresolved
  activations; receipt/admission transactions exclusively reserve the stake.
- A fresh scan covers recent chain history; configure the top-level `start_block`
  for older retained history before the first scan.
- An answer receipt carries refundable 0.5 KAS, separate from the 2-KAS reward.
  Reclaiming a receipt before admission prevents that admission.
