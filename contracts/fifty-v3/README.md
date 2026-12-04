# Fifty3: trusted server-clock scheduling

Profile `oracle-fifty-atomic/3` retains the requested Unix timestamp in `queryAt` and the manifest unchanged. It removes only the Job activation `tx.time >= queryAt` requirement; activation uses native lock time zero. The timestamp-domain metadata validation remains.

The worker and protected signer enforce server-clock scheduling and reject future requests and early API observations. The blockchain does not attest that activation or an answer occurred after the requested wall-clock time. Other nodes can bypass local clock policy; this profile explicitly trusts participating server clocks and software.

All other Fifty2 behavior remains: genesis authentication, manifest commitment, pledge binding, node signatures, whole-stake DAA maturity, exact-decimal records, duplicate-node SMT, weighted lower median, 2-KAS atomic rewards, authority-controlled closure and terminal-anchor reclamation. Imported StakeV5 and token programs are unchanged.

Existing `oracle-fifty-atomic/2` artifacts and deployed jobs retain their timestamp lock and consensus-median semantics. Fifty3 is a separately compiled additive profile; existing job scripts are not replaced or reinterpreted.

The pinned Argent compiler builds the Job, FiftyConsumer and ClosedReader bundles from the sources in this directory. `provenance.json` records compiler revisions, commands, timing trust and file hashes; `SHA256SUMS` verifies sources and generated artifacts. Local VM/consensus and public-network validation are separate acceptance stages.
