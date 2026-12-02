# Operating budgets and protocol boundaries

Local budgets protect a node from unbounded memory, disk and hostile network work. Set them in configuration for the host's capacity. Exceeding a budget returns an error; it does not authorize skipping accepted jobs or replacing signed transactions.

| Setting | Default | Purpose |
| --- | ---: | --- |
| `workers` | 4 | Concurrent round owners, including queued preparation/publication |
| `poll_seconds` | 5 | Idle scan interval; active short rounds request earlier scans |
| `shutdown_grace_seconds` | 5 | Drain before cancellation |
| `max_fee_sompi` | 25000000 | Operator ceiling per transaction, not required wallet balance |
| `max_funding_inputs` | 20 | Maximum funding prefix for result publication |
| `http.concurrency` | 8 | Active HTTP attempts and cached pinned clients |
| `http.dns_concurrency` | 8 | Outstanding OS DNS calls, including timed-out calls |
| `http.attempt_timeout_ms` | 30000 | Additional local per-attempt timeout |
| `http.retry_backoff_ms` | 100 | Initial exponential retry delay; zero permitted |
| `scan.max_anchors_per_scan` | 32 | Complete accepting anchors per batch; range 1..256 |
| `scan.bootstrap_depth` | 64 | Recent parents at fresh startup; range 1..256 |
| `scan.max_reorg_anchors` | 128 | Removed anchors examined; range 1..255 |
| `scan.max_block_bytes` | 8388608 | Complete block body bytes |
| `scan.max_scan_bytes` | 8388608 | Complete emitted scan bytes, including indivisible groups |
| `scan.max_cache_bytes` | 16777216 | Immutable bodies; must fit one maximum block |
| `scan.max_response_bytes` | 8388608 | RPC response and confirmation/reorg proof bytes |
| `scan.max_merge_blocks` | 4096 | Related merge bodies per accepting group |
| `storage.max_jobs` | 256 | Retained jobs |
| `storage.max_reports` | 4096 | Shared report/operator outbox records |
| `storage.max_wallet_cells` | 2048 | Cells per live/recovery table |
| `storage.max_report_bytes` | 2097152 | Individual report/snapshot bytes |
| `storage.max_db_bytes` | 67108864 | SQLite main-file page budget, minimum 65536 |
| `storage.max_outbox_bytes` | 33554432 | Shared serialized outbox bytes |
| `storage.max_wallet_bytes` | 8388608 | Shared live/recovery wallet-cell bytes |

Positive typed settings reject invalid values instead of silently falling back. Worker and funding counts have no historical small fixed upper ceiling; addressable arithmetic, actual transaction mass and available resources still apply. Storage pressure retains signed state and blocks new work. Monitor disk space separately: SQLite WAL and filesystem overhead are additional to the main-file page budget.

Recovery retains 256 anchors within a 64-KiB journal. Recovery beyond that horizon needs independent proofs or manual intervention. Fresh startup scans recent history; it is not archival replay. An indivisible acceptance group larger than its budget needs a budget adjustment. RPC operations have a 30-second total deadline, with a two-worker multiplexed runtime. SQLite writers wait at most ten seconds.

Transport keeps five redirects, eight public address candidates after validating all DNS answers, a two-second connection cap, 64 gzip members, and bounded cookies (32 entries, 16 KiB total, 4 KiB per header). DNS is revalidated before client reuse. OS resolver calls cannot be forcibly cancelled; their outstanding count remains bounded. Shutdown grace begins when the drain is invoked; it cannot forcibly terminate an unrelated in-progress OS/RPC call.

The committed protocol allows up to three API sources, at most three retries, source timeout at most 30000 ms and response at most 4 MiB. Exact JSON values retain their original token and are bounded to 16384 UTF-8 bytes. Local settings cannot extend a signed collection window, publication deadline or supported manifest profile. Late work is rejected.

Canonical sizes, hash domains, token lineage, contract identities, integer domains and Kaspa transaction mass are protocol/consensus boundaries. The pinned KCC20 contract permits two delegates and three token outputs. Wallet preparation has a 4-MiB request budget and checks actual fees, mass and VM execution. See [contract security](CONTRACT-SECURITY.md) for remaining contract/compiler/builder guards and their meaning.

## Token balance discovery

`--wallet-balance` uses one complete Kasvio snapshot or falls back to one Kascov
snapshot, followed by local RPC checks of its listed SOLUNI outputs. The supported
balance is the pinned unborrowed owner-scheme-00 profile; locked pledges are
separate. Reserved outputs count toward the snapshot total and are deducted from
the available amount. Candidate rows remain temporary; funding uses the local
accepted journal.

Public index requests use fixed HTTPS endpoints, no redirects or ambient proxy,
strict JSON parsing and a 1-MiB response limit. Kasvio has a 2.5-second request
budget; Kascov has a seven-second snapshot budget with at most 2.5 seconds per
request. Snapshots allow at most 20,000 rows within the response byte budget.
Freshness permits at most 120 seconds of age and five seconds of
future clock skew. Kascov must also be at most 1,200 DAA steps behind the local
node. Local proof queries retain the RPC deadline and UTXO response limits.

Incomplete, stale or contradictory evidence makes that source unavailable.
Failure of both sources yields a `null` token amount rather than an assumed zero;
the locally observed amount remains available separately. A verified zero is
accepted from a valid snapshot. `token_index_complete` records indexer-declared
completeness checked for internal consistency and known live cells;
`token_history_complete` remains false. The node independently proves current
ownership of listed cells, not chain-wide completeness of an external index.

Fresh installations use a 0.25 KAS per-transaction fee ceiling. Existing explicit
ceilings remain unchanged. This ceiling is not a fee surcharge: transactions pay
only the calculated relay/inclusion requirement. Synthetic 14,000-token fixtures
at 100 sompi per mass cost 0.140238 KAS per answer and 0.168567 KAS per claim;
a 46,465-byte, three-source payload costs 0.208128 KAS for its claim. These are
measured cases, not a guarantee for every payload, input count or network load.
The separate 0.5 KAS receipt carrier remains locked and is owner-refundable.
