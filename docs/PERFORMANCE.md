# Oracle job latency and capacity

## Baseline

The 2026-12-08 three-job v2.0.4 trial first appeared in the Indexer at
09:43:33.398783 UTC. Time from that observation to the first Main `Submitted`
event was 5.9, 17.2 and 28.6 seconds. Time to the final accepted Admit was
6:29.9, 48.5 and 2:21.1. All three eventually confirmed and earned 2 KAS
each. A Main `Submitted` event follows the Signer's accepted-BlockDAG proof;
it is later than the network broadcast. The baseline did not isolate API time.

## Stage events

The Indexer and Main emit one JSON-line event per milestone:

```json
{"event":"oracle_job_stage","job_id":"<hex job id>","stage":"api_start","timestamp_ms":0}
```

`timestamp_ms` is UTC Unix milliseconds. `txid` is present on transaction
stages. Valid stages are `indexed`, `queued`, `api_start`, `api_done`,
`prepared`, `stake_wait`, `send_started`, `signer_accepted` and
`journal_confirmed`. Logs contain IDs and timing only; never API response
bodies, wallet credentials or private keys.

Run `python3 tools/latency_report.py <json-lines-log>` to summarize queue,
API, preparation, Stake wait, accepted-DAG and journal confirmation durations
per job. External API time and selected-chain acceptance time must be reported
separately from local scheduler delay.

## Capacity boundary

Waiting jobs use bounded logical state, not one thread each. The ready queue,
HTTP collection, RPC preparation and Signer calls have separate limits. The
Signer accepts at most 16 simultaneous Unix-socket connections. The deployed
wallet has one canonical StakeV5 gate/token pair: Receipt and Admit spend that
pair and must use its accepted successor in sequence. Adding Main worker
threads cannot make those transactions parallel on this wallet.

Benchmark 3, 300 and 1,000 due jobs. Record p50/p95/p99 queue wait per phase,
throughput, maximum active tasks, pending proof age, memory and SQLite/WAL
size. Compare repeated runs with the same API and chain fixtures before
choosing production lane limits. A finite pool cannot promise that all 300
jobs finish in a few seconds when network calls or the shared Stake gate are
the limiting resource.
