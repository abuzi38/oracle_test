# FiftyV2: additive-stake profile and reclaimable terminal anchor

This independently compiled profile imports the actual StakeV5 source. It reads
fixed-width current `totalAtoms` and authenticates matching Gate/receipt quantity,
birth, immutable genesis amount, node, network and answer. Whole-stake resets
therefore affect job-anchor eligibility and maturity; reward admission cannot
reuse an old receipt's age after an amount change.

Fifty answers, EXACT64 decimal encoding, per-node duplicate SMT, weighted lower
median, exact2-KAS atomic node reward and owner/caller-authorized atomic final
refund remain. Stake tiers affect median weight; each accepted node reward is
still2 KAS. Previous v4/Fifty bytecode is not replaced.

Finalize retains the closed result in a1-KAS result output. The new
`Job.reclaim_anchor` entry explicitly terminates that closed output and refunds
its FULL carrier: wallet owner SIGALL to that owner, or the real authorized caller
continuation with its existing value plus1 KAS. A caller output must preserve its
script. The reference Consumer has its own owner-SIGALL `reclaim_anchor` entry,
which preserves its entire application state and script so already refunded
SOLUNI remain spendable by its normal withdrawal entry. Fees use separate inputs.

Only closed phases3/4 can reclaim; an accepting or merely completed-but-not-closed
job cannot. The caller must be the exact current job's authorized caller. Final
records remain auditable from the public accepted close transaction and subsequent
spending witness after anchor redemption, but no live on-chain result UTXO remains.
Applications needing continued live inspection should delay redemption.

Rust `src/fifty_v2.rs` loads these artifacts into a separate adapter and exposes
`AnchorReclaimRequest` / `prepare_anchor_reclaim`. A normal unsigned prepared
transaction freezes compute/storage commitments before external SIGALL signing.
This profile is not automatically suitable for a legacy consumer with a different
compiled observed-Job interface.
