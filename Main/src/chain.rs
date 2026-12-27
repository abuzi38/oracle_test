//! Accepted-chain and live-input gates before Oracle signing.
use crate::indexer::JobRecord;
use anyhow::{Context, Result, ensure};
use oracle_node::{
    chain::{contracts::address, rpc::Rpc},
    fifty::{self, ChainCell},
};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

const MAX_CURSOR_LAG: usize = 4096;
const MAX_UTXOS_PER_ADDRESS: usize = 10_000;
const MAX_CHAIN_RACE_RESTARTS: usize = 3;

/// A selected-chain snapshot changed while its RPC pages were being read.
/// Callers must defer job work and try again with a fresh Indexer cursor.
#[derive(Debug)]
pub struct SelectedChainRace;

impl std::fmt::Display for SelectedChainRace {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("selected chain changed during verification")
    }
}

impl std::error::Error for SelectedChainRace {}

#[derive(Debug)]
pub struct JobHeadNotLive;

impl std::fmt::Display for JobHeadNotLive {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("job head is no longer live")
    }
}

impl std::error::Error for JobHeadNotLive {}

#[derive(Debug, Clone)]
pub struct ChainHealth {
    pub tip: String,
    pub lag: usize,
}

#[derive(Debug, Clone)]
pub struct ChainDelta {
    pub tip: String,
    pub lag: usize,
    pub removed: std::collections::BTreeSet<String>,
}

#[derive(Debug, Clone)]
pub struct ChainPage {
    pub reached_sampled_tip: bool,
    pub cursor: String,
    pub tip: String,
    pub removed: std::collections::BTreeSet<String>,
}

#[derive(Debug, Clone)]
pub struct LiveJob {
    pub job: ChainCell,
    pub pledge: Option<ChainCell>,
    pub token: Option<ChainCell>,
}

#[derive(Debug)]
pub struct RemovedIndexerCursor;

impl std::fmt::Display for RemovedIndexerCursor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Indexer cursor left selected chain")
    }
}

impl std::error::Error for RemovedIndexerCursor {}

pub struct ChainVerifier {
    rpc: Arc<dyn Rpc>,
}

impl ChainVerifier {
    pub fn new(rpc: Arc<dyn Rpc>) -> Self {
        Self { rpc }
    }

    /// A cursor may lag the tip, but it must remain on the selected chain.
    pub fn cursor_health(&self, cursor: &str) -> Result<ChainHealth> {
        let delta = self.selected_chain_delta(cursor)?;
        if !delta.removed.is_empty() {
            anyhow::bail!(RemovedIndexerCursor);
        }
        Ok(ChainHealth {
            tip: delta.tip,
            lag: delta.lag,
        })
    }

    /// One bounded RPC page for a durable recovery cursor. Callers commit each
    /// page before asking for the next, so downtime has no total block limit.
    pub fn selected_chain_page(&self, cursor: &str) -> Result<ChainPage> {
        ensure!(hex32(cursor), "invalid recovery cursor");
        let info = self.rpc.call("getInfo", &json!({}))?;
        let dag = self.rpc.call("getBlockDagInfo", &json!({}))?;
        ensure!(
            info["isSynced"] == true
                && info["isUtxoIndexed"] == true
                && dag["networkName"] == "kaspa-mainnet",
            "synchronized indexed Kaspa mainnet node required"
        );
        let tip = self.rpc.call("getSelectedTipHash", &json!({}))?["selectedTipHash"]
            .as_str()
            .context("selected tip missing")?
            .to_owned();
        ensure!(hex32(&tip), "invalid selected tip");
        if cursor == tip {
            return Ok(ChainPage {
                reached_sampled_tip: true,
                cursor: tip.clone(),
                tip,
                removed: Default::default(),
            });
        }
        let chain = self.rpc.call(
            "getVirtualChainFromBlock",
            &json!({"startHash":cursor,"includeAcceptedTransactionIds":false}),
        )?;
        ensure!(
            serde_json::to_vec(&chain)?.len() <= 8 * 1024 * 1024,
            "selected chain recovery page exceeds size bound"
        );
        let added = chain["addedChainBlockHashes"]
            .as_array()
            .context("selected chain page missing")?;
        if added.is_empty() {
            let removed_page = chain["removedChainBlockHashes"]
                .as_array()
                .context("removed chain page missing")?;
            let (removed, ancestor) = self.removed_ancestor(cursor, removed_page)?;
            let fresh_tip = self.rpc.call("getSelectedTipHash", &json!({}))?["selectedTipHash"]
                .as_str()
                .context("fresh selected tip missing")?
                .to_owned();
            ensure!(hex32(&fresh_tip), "invalid fresh selected tip");
            if fresh_tip != ancestor {
                return Err(SelectedChainRace.into());
            }
            return Ok(ChainPage {
                reached_sampled_tip: true,
                cursor: fresh_tip.clone(),
                tip: fresh_tip,
                removed,
            });
        }
        ensure!(
            added.len() <= MAX_CURSOR_LAG,
            "invalid selected chain recovery page"
        );
        let mut seen = std::collections::BTreeSet::new();
        for value in added {
            let hash = value.as_str().context("added block hash missing")?;
            ensure!(
                hex32(hash) && seen.insert(hash),
                "invalid or duplicate added block hash"
            );
        }
        let reached_sampled_tip = seen.contains(tip.as_str());
        let next = if reached_sampled_tip {
            tip.clone()
        } else {
            added
                .last()
                .and_then(Value::as_str)
                .context("selected chain page tail missing")?
                .to_owned()
        };
        ensure!(next != cursor, "selected chain recovery did not advance");
        let removed_page = chain["removedChainBlockHashes"]
            .as_array()
            .context("removed chain page missing")?;
        let (removed, ancestor) = self.removed_ancestor(cursor, removed_page)?;
        let first = added[0].as_str().context("added block hash missing")?;
        ensure!(
            !removed.contains(first) && first != ancestor,
            "added path overlaps removed path or ancestor"
        );
        ensure!(
            self.selected_parent(first)? == ancestor,
            "added path does not continue ancestor"
        );
        Ok(ChainPage {
            reached_sampled_tip,
            cursor: next,
            tip,
            removed,
        })
    }

    /// Resolve every page up to a stable selected tip. The RPC truncates long
    /// responses without a continuation flag, so the final hash must equal tip.
    pub fn selected_chain_delta(&self, cursor: &str) -> Result<ChainDelta> {
        ensure!(hex32(cursor), "invalid Indexer cursor");
        let info = self.rpc.call("getInfo", &json!({}))?;
        let dag = self.rpc.call("getBlockDagInfo", &json!({}))?;
        ensure!(
            info["isSynced"] == true
                && info["isUtxoIndexed"] == true
                && dag["networkName"] == "kaspa-mainnet",
            "synchronized indexed Kaspa mainnet node required"
        );
        'sample: for attempt in 0..=MAX_CHAIN_RACE_RESTARTS {
            let sampled_tip = self.rpc.call("getSelectedTipHash", &json!({}))?["selectedTipHash"]
                .as_str()
                .context("selected tip missing")?
                .to_owned();
            ensure!(hex32(&sampled_tip), "invalid selected tip");
            let mut current = cursor.to_owned();
            let mut removed = std::collections::BTreeSet::new();
            let mut seen = std::collections::BTreeSet::new();
            let mut lag: usize = 0;
            let mut first_page = true;
            while current != sampled_tip {
                let chain = self.rpc.call(
                    "getVirtualChainFromBlock",
                    &json!({
                        "startHash":current,"includeAcceptedTransactionIds":false
                    }),
                )?;
                ensure!(
                    serde_json::to_vec(&chain)?.len() <= 8 * 1024 * 1024,
                    "selected chain page exceeds size bound"
                );
                let removed_page = chain["removedChainBlockHashes"]
                    .as_array()
                    .context("removed chain path missing")?;
                ensure!(
                    removed_page.len() <= MAX_CURSOR_LAG,
                    "removed chain page exceeds bound"
                );
                let mut page_removed = std::collections::BTreeSet::new();
                for block in removed_page {
                    let hash = block.as_str().context("removed block hash missing")?;
                    ensure!(
                        hex32(hash) && page_removed.insert(hash.to_owned()),
                        "invalid or duplicate removed block hash"
                    );
                }
                // A later page may remove a block obtained on an earlier page.
                // That says nothing about the original Indexer cursor. Restart
                // from that cursor instead of treating the whole path as removed.
                if !first_page && !page_removed.is_empty() {
                    if attempt == MAX_CHAIN_RACE_RESTARTS {
                        return Err(SelectedChainRace.into());
                    }
                    continue 'sample;
                }
                removed.extend(page_removed);
                let added = chain["addedChainBlockHashes"]
                    .as_array()
                    .context("added chain path missing")?;
                if added.is_empty() {
                    let ancestor = if removed_page.is_empty() {
                        current.clone()
                    } else {
                        // A removed-only page rolls the selected tip back to
                        // the parent of the last removed block.
                        self.removed_ancestor(&current, removed_page)?.1
                    };
                    let fresh_tip =
                        self.rpc.call("getSelectedTipHash", &json!({}))?["selectedTipHash"]
                            .as_str()
                            .context("fresh selected tip missing")?
                            .to_owned();
                    ensure!(hex32(&fresh_tip), "invalid fresh selected tip");
                    if fresh_tip != ancestor {
                        if attempt == MAX_CHAIN_RACE_RESTARTS {
                            return Err(SelectedChainRace.into());
                        }
                        continue 'sample;
                    }
                    current = ancestor;
                    break;
                }
                let mut reached = false;
                for block in added {
                    let hash = block.as_str().context("added block hash missing")?;
                    ensure!(
                        hex32(hash) && seen.insert(hash.to_owned()),
                        "invalid or duplicate selected block hash"
                    );
                    reached |= hash == sampled_tip;
                }
                lag = lag
                    .checked_add(added.len())
                    .context("selected branch overflow")?;
                ensure!(lag <= MAX_CURSOR_LAG, "Indexer cursor is too far behind");
                current = added
                    .last()
                    .and_then(Value::as_str)
                    .context("selected chain page has no tail")?
                    .to_owned();
                first_page = false;
                if reached {
                    break;
                }
            }
            return Ok(ChainDelta {
                tip: current,
                lag,
                removed,
            });
        }
        unreachable!("bounded selected-chain retry always returns")
    }

    /// Revalidate the authenticated Indexer record against unspent Kaspa cells.
    pub fn refresh_job(&self, record: &JobRecord) -> Result<LiveJob> {
        let adapter = fifty::adapter_for_cell(&record.cell)?;
        let view = adapter.validate_job(&record.cell)?;
        ensure!(
            view.phase == record.phase,
            "Indexer phase differs from covenant"
        );
        ensure!(
            hex::encode(view.manifest_hash) == oracle_node::fifty_manifest::hash(&record.manifest)?,
            "Indexer manifest differs from covenant"
        );
        adapter.validate_job_origin(&record.cell, &record.origin)?;
        let job = self.live_cell(&record.cell)?.ok_or(JobHeadNotLive)?;
        if record.phase == 0 {
            let pledge = self
                .live_cell(&record.pledge)?
                .context("job pledge is no longer live")?;
            let token = self
                .live_cell(&record.token)?
                .context("job token is no longer live")?;
            Ok(LiveJob {
                job,
                pledge: Some(pledge),
                token: Some(token),
            })
        } else {
            Ok(LiveJob {
                job,
                pledge: None,
                token: None,
            })
        }
    }

    /// Every input to a prepared transaction must still match its exact live UTXO.
    pub fn validate_inputs(&self, inputs: &[ChainCell]) -> Result<()> {
        ensure!(!inputs.is_empty(), "prepared transaction has no inputs");
        let mut addresses = Vec::new();
        let mut counts = HashMap::new();
        let mut expected = HashMap::new();
        let txids: Vec<_> = inputs
            .iter()
            .map(|i| i.outpoint.transaction_id.to_string())
            .collect();
        for (input, txid) in inputs.iter().zip(&txids) {
            let key = (txid.as_str(), input.outpoint.index);
            ensure!(
                expected.insert(key, input).is_none(),
                "duplicate prepared input"
            );
            let script = input.utxo.script_public_key.script();
            // Supported P2PK and P2SH scripts map one-to-one to addresses.
            if counts.insert(hex::encode(script), 0usize).is_none() {
                addresses.push(address(script)?);
            }
        }
        // Each pass needs its own snapshot, including the pass after reservation.
        let response = self
            .rpc
            .call("getUtxosByAddresses", &json!({"addresses":addresses}))?;
        let entries = response["entries"]
            .as_array()
            .context("live UTXO list missing")?;
        ensure!(
            entries.len() <= MAX_UTXOS_PER_ADDRESS.saturating_mul(addresses.len()),
            "live UTXO list exceeds capacity"
        );
        let mut found = HashSet::new();
        for row in entries {
            // Larger combined responses must also respect each address's limit.
            if entries.len() > MAX_UTXOS_PER_ADDRESS {
                let count = row["utxoEntry"]["scriptPublicKey"]["scriptPublicKey"]
                    .as_str()
                    .and_then(|script| counts.get_mut(script))
                    .context("unexpected live UTXO script")?;
                *count += 1;
                ensure!(
                    *count <= MAX_UTXOS_PER_ADDRESS,
                    "live UTXO list exceeds capacity"
                );
            }
            let point = &row["outpoint"];
            let Some(txid) = point["transactionId"].as_str() else {
                continue;
            };
            let Some(index) = point["index"].as_u64().and_then(|n| u32::try_from(n).ok()) else {
                continue;
            };
            if let Some(input) = expected.get(&(txid, index)) {
                ensure!(found.insert(input.outpoint), "duplicate live UTXO proof");
                ensure!(same_utxo(row, input), "live UTXO identity changed");
            }
        }
        ensure!(
            found.len() == inputs.len(),
            "prepared input was spent or changed"
        );
        Ok(())
    }

    pub fn validate_before_submit(&self, cursor: &str, inputs: &[ChainCell]) -> Result<()> {
        self.cursor_health(cursor)?;
        self.validate_inputs(inputs)
    }

    fn live_cell(&self, expected: &ChainCell) -> Result<Option<ChainCell>> {
        let addr = address(expected.utxo.script_public_key.script())?;
        let response = self
            .rpc
            .call("getUtxosByAddresses", &json!({"addresses":[addr]}))?;
        let entries = response["entries"]
            .as_array()
            .context("live UTXO list missing")?;
        ensure!(
            entries.len() <= MAX_UTXOS_PER_ADDRESS,
            "live UTXO list exceeds capacity"
        );
        let mut found = None;
        for row in entries {
            if row["outpoint"]["transactionId"] != expected.outpoint.transaction_id.to_string()
                || row["outpoint"]["index"] != expected.outpoint.index
            {
                continue;
            }
            ensure!(found.is_none(), "duplicate live UTXO proof");
            ensure!(same_utxo(row, expected), "live UTXO identity changed");
            found = Some(expected.clone());
        }
        Ok(found)
    }

    fn removed_ancestor(
        &self,
        cursor: &str,
        removed: &[Value],
    ) -> Result<(std::collections::BTreeSet<String>, String)> {
        ensure!(
            removed.len() <= MAX_CURSOR_LAG,
            "removed chain page exceeds bound"
        );
        let mut ancestor = cursor.to_owned();
        let mut seen = std::collections::BTreeSet::new();
        for value in removed {
            let hash = value.as_str().context("removed block hash missing")?;
            ensure!(hex32(hash), "invalid removed block hash");
            ensure!(hash == ancestor, "removed path does not continue cursor");
            ensure!(seen.insert(hash.to_owned()), "duplicate removed block hash");
            ancestor = self.selected_parent(hash)?;
        }
        ensure!(!seen.contains(&ancestor), "removed path is cyclic");
        Ok((seen, ancestor))
    }

    fn selected_parent(&self, hash: &str) -> Result<String> {
        let response = self.rpc.call(
            "getBlock",
            &json!({"hash":hash,"includeTransactions":false}),
        )?;
        ensure!(
            serde_json::to_vec(&response)?.len() <= 8 * 1024 * 1024,
            "selected block exceeds size bound"
        );
        let verbose = &response["block"]["verboseData"];
        ensure!(verbose["hash"] == hash, "selected block identity differs");
        let parent = verbose["selectedParentHash"]
            .as_str()
            .context("selected block parent missing")?
            .to_owned();
        ensure!(hex32(&parent), "invalid selected block parent");
        Ok(parent)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct TipAdvancesDuringPage {
        tip_reads: AtomicUsize,
    }

    impl Rpc for TipAdvancesDuringPage {
        fn call(&self, method: &str, request: &Value) -> Result<Value> {
            let start = "aa".repeat(32);
            let sampled_tip = "bb".repeat(32);
            let newer_tip = "cc".repeat(32);
            match method {
                "getInfo" => Ok(json!({"isSynced":true,"isUtxoIndexed":true})),
                "getBlockDagInfo" => Ok(json!({"networkName":"kaspa-mainnet"})),
                "getSelectedTipHash" => {
                    let read = self.tip_reads.fetch_add(1, Ordering::SeqCst);
                    Ok(json!({"selectedTipHash":if read == 0 {sampled_tip} else {newer_tip}}))
                }
                "getVirtualChainFromBlock" if request["startHash"] == start => Ok(json!({
                    "removedChainBlockHashes":[],
                    "addedChainBlockHashes":[sampled_tip,newer_tip]
                })),
                "getBlock" if request["hash"] == sampled_tip => Ok(json!({
                    "block":{"verboseData":{"hash":sampled_tip,"selectedParentHash":start}}
                })),
                "getVirtualChainFromBlock" => Ok(json!({
                    "removedChainBlockHashes":[],
                    "addedChainBlockHashes":[]
                })),
                _ => anyhow::bail!("unexpected RPC method"),
            }
        }
    }

    #[test]
    fn recovery_page_stops_at_sampled_tip_when_chain_advances() {
        let rpc = Arc::new(TipAdvancesDuringPage {
            tip_reads: AtomicUsize::new(0),
        });
        let page = ChainVerifier::new(rpc)
            .selected_chain_page(&"aa".repeat(32))
            .unwrap();
        assert_eq!(page.tip, "bb".repeat(32));
        assert_eq!(page.cursor, "bb".repeat(32));
        assert!(page.reached_sampled_tip);
    }

    #[test]
    fn recovery_page_accepts_empty_path_when_tip_moves_back_to_cursor() {
        struct TipReturnsToCursor {
            reads: AtomicUsize,
        }
        impl Rpc for TipReturnsToCursor {
            fn call(&self, method: &str, _: &Value) -> Result<Value> {
                match method {
                    "getInfo" => Ok(json!({"isSynced":true,"isUtxoIndexed":true})),
                    "getBlockDagInfo" => Ok(json!({"networkName":"kaspa-mainnet"})),
                    "getSelectedTipHash" => {
                        let read = self.reads.fetch_add(1, Ordering::SeqCst);
                        Ok(
                            json!({"selectedTipHash":if read == 0 {"bb".repeat(32)} else {"aa".repeat(32)}}),
                        )
                    }
                    "getVirtualChainFromBlock" => Ok(json!({
                        "removedChainBlockHashes":[],"addedChainBlockHashes":[]
                    })),
                    _ => anyhow::bail!("unexpected RPC method"),
                }
            }
        }
        let page = ChainVerifier::new(Arc::new(TipReturnsToCursor {
            reads: AtomicUsize::new(0),
        }))
        .selected_chain_page(&"aa".repeat(32))
        .unwrap();
        assert!(page.reached_sampled_tip);
        assert_eq!(page.cursor, "aa".repeat(32));
        assert!(page.removed.is_empty());
    }

    #[test]
    fn recovery_page_rejects_removed_path_unrelated_to_durable_cursor() {
        struct BadRemovedPath;
        impl Rpc for BadRemovedPath {
            fn call(&self, method: &str, _: &Value) -> Result<Value> {
                match method {
                    "getInfo" => Ok(json!({"isSynced":true,"isUtxoIndexed":true})),
                    "getBlockDagInfo" => Ok(json!({"networkName":"kaspa-mainnet"})),
                    "getSelectedTipHash" => Ok(json!({"selectedTipHash":"bb".repeat(32)})),
                    "getVirtualChainFromBlock" => Ok(json!({
                        "removedChainBlockHashes":["cc".repeat(32)],
                        "addedChainBlockHashes":["bb".repeat(32)]
                    })),
                    _ => anyhow::bail!("unexpected RPC method"),
                }
            }
        }
        let error = ChainVerifier::new(Arc::new(BadRemovedPath))
            .selected_chain_page(&"aa".repeat(32))
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("removed path does not continue cursor")
        );
    }

    #[test]
    fn recovery_page_rejects_first_added_block_from_unrelated_ancestor() {
        struct BadAddedParent;
        impl Rpc for BadAddedParent {
            fn call(&self, method: &str, request: &Value) -> Result<Value> {
                match method {
                    "getInfo" => Ok(json!({"isSynced":true,"isUtxoIndexed":true})),
                    "getBlockDagInfo" => Ok(json!({"networkName":"kaspa-mainnet"})),
                    "getSelectedTipHash" => Ok(json!({"selectedTipHash":"bb".repeat(32)})),
                    "getVirtualChainFromBlock" => Ok(json!({
                        "removedChainBlockHashes":[],
                        "addedChainBlockHashes":["bb".repeat(32)]
                    })),
                    "getBlock" if request["hash"] == "bb".repeat(32) => Ok(json!({
                        "block":{"verboseData":{"hash":"bb".repeat(32),"selectedParentHash":"cc".repeat(32)}}
                    })),
                    _ => anyhow::bail!("unexpected RPC method"),
                }
            }
        }
        let error = ChainVerifier::new(Arc::new(BadAddedParent))
            .selected_chain_page(&"aa".repeat(32))
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("added path does not continue ancestor")
        );
    }

    #[test]
    fn cursor_health_rejects_removed_cursor() {
        struct Removed;
        impl Rpc for Removed {
            fn call(&self, method: &str, _: &Value) -> Result<Value> {
                match method {
                    "getInfo" => Ok(json!({"isSynced":true,"isUtxoIndexed":true})),
                    "getBlockDagInfo" => Ok(json!({"networkName":"kaspa-mainnet"})),
                    "getSelectedTipHash" => Ok(json!({"selectedTipHash":"bb".repeat(32)})),
                    "getVirtualChainFromBlock" => Ok(
                        json!({"removedChainBlockHashes":["aa".repeat(32)],"addedChainBlockHashes":["bb".repeat(32)]}),
                    ),
                    _ => anyhow::bail!("unexpected RPC"),
                }
            }
        }
        assert!(
            ChainVerifier::new(Arc::new(Removed))
                .cursor_health(&"aa".repeat(32))
                .is_err()
        );
    }

    #[test]
    fn removed_only_reorg_to_ancestor_is_reported_without_added_blocks() {
        struct RemovedOnly;
        impl Rpc for RemovedOnly {
            fn call(&self, method: &str, request: &Value) -> Result<Value> {
                match method {
                    "getInfo" => Ok(json!({"isSynced":true,"isUtxoIndexed":true})),
                    "getBlockDagInfo" => Ok(json!({"networkName":"kaspa-mainnet"})),
                    "getSelectedTipHash" => Ok(json!({"selectedTipHash":"bb".repeat(32)})),
                    "getBlock" if request["hash"] == "aa".repeat(32) => Ok(json!({
                        "block":{"verboseData":{"hash":"aa".repeat(32),"selectedParentHash":"bb".repeat(32)}}
                    })),
                    "getVirtualChainFromBlock" => Ok(json!({
                        "removedChainBlockHashes":["aa".repeat(32)],
                        "addedChainBlockHashes":[]
                    })),
                    _ => anyhow::bail!("unexpected RPC method"),
                }
            }
        }
        let verifier = ChainVerifier::new(Arc::new(RemovedOnly));
        let delta = verifier.selected_chain_delta(&"aa".repeat(32)).unwrap();
        assert_eq!(delta.tip, "bb".repeat(32));
        assert_eq!(delta.lag, 0);
        assert!(delta.removed.contains(&"aa".repeat(32)));
        let page = verifier.selected_chain_page(&"aa".repeat(32)).unwrap();
        assert_eq!(page.cursor, "bb".repeat(32));
        assert!(page.reached_sampled_tip);
        assert!(page.removed.contains(&"aa".repeat(32)));
        assert!(verifier.cursor_health(&"aa".repeat(32)).is_err());
    }

    #[test]
    fn removed_only_reorg_defers_if_fresh_tip_is_not_proven_ancestor() {
        struct MismatchedTip;
        impl Rpc for MismatchedTip {
            fn call(&self, method: &str, request: &Value) -> Result<Value> {
                match method {
                    "getInfo" => Ok(json!({"isSynced":true,"isUtxoIndexed":true})),
                    "getBlockDagInfo" => Ok(json!({"networkName":"kaspa-mainnet"})),
                    "getSelectedTipHash" => Ok(json!({"selectedTipHash":"cc".repeat(32)})),
                    "getVirtualChainFromBlock" => Ok(json!({
                        "removedChainBlockHashes":["aa".repeat(32)],
                        "addedChainBlockHashes":[]
                    })),
                    "getBlock" if request["hash"] == "aa".repeat(32) => Ok(json!({
                        "block":{"verboseData":{"hash":"aa".repeat(32),"selectedParentHash":"bb".repeat(32)}}
                    })),
                    _ => anyhow::bail!("unexpected RPC method"),
                }
            }
        }
        let verifier = ChainVerifier::new(Arc::new(MismatchedTip));
        assert!(
            verifier
                .selected_chain_delta(&"aa".repeat(32))
                .unwrap_err()
                .is::<SelectedChainRace>()
        );
        assert!(
            verifier
                .selected_chain_page(&"aa".repeat(32))
                .unwrap_err()
                .is::<SelectedChainRace>()
        );
    }

    #[test]
    fn cursor_health_allows_tip_to_keep_advancing() {
        struct Moving;
        impl Rpc for Moving {
            fn call(&self, method: &str, _: &Value) -> Result<Value> {
                match method {
                    "getInfo" => Ok(json!({"isSynced":true,"isUtxoIndexed":true})),
                    "getBlockDagInfo" => Ok(json!({"networkName":"kaspa-mainnet"})),
                    "getSelectedTipHash" => Ok(json!({"selectedTipHash":"bb".repeat(32)})),
                    "getVirtualChainFromBlock" => Ok(
                        json!({"removedChainBlockHashes":[],"addedChainBlockHashes":["bb".repeat(32),"cc".repeat(32)]}),
                    ),
                    _ => anyhow::bail!("unexpected RPC"),
                }
            }
        }
        assert!(
            ChainVerifier::new(Arc::new(Moving))
                .cursor_health(&"aa".repeat(32))
                .is_ok()
        );
    }

    #[test]
    fn cursor_health_accepts_page_past_sampled_tip_when_new_tip_is_stable() {
        let rpc = Arc::new(TipAdvancesDuringPage {
            tip_reads: AtomicUsize::new(0),
        });
        let verifier = ChainVerifier::new(rpc);
        let health = verifier.cursor_health(&"aa".repeat(32)).unwrap();
        assert_eq!(health.tip, "cc".repeat(32));
        assert_eq!(health.lag, 2);
    }

    #[test]
    fn cursor_health_accepts_empty_page_only_when_cursor_is_fresh_tip() {
        struct TipMovesToCursor {
            reads: AtomicUsize,
            removed: bool,
            fresh_tip_is_cursor: bool,
        }
        impl Rpc for TipMovesToCursor {
            fn call(&self, method: &str, _: &Value) -> Result<Value> {
                match method {
                    "getInfo" => Ok(json!({"isSynced":true,"isUtxoIndexed":true})),
                    "getBlockDagInfo" => Ok(json!({"networkName":"kaspa-mainnet"})),
                    "getSelectedTipHash" => {
                        let read = self.reads.fetch_add(1, Ordering::SeqCst);
                        let tip = if read == 0 {
                            "bb".repeat(32)
                        } else if self.fresh_tip_is_cursor {
                            "aa".repeat(32)
                        } else {
                            "cc".repeat(32)
                        };
                        Ok(json!({"selectedTipHash":tip}))
                    }
                    "getVirtualChainFromBlock" => Ok(json!({
                        "removedChainBlockHashes":if self.removed {vec!["aa".repeat(32)]} else {vec![]},
                        "addedChainBlockHashes":[]
                    })),
                    _ => anyhow::bail!("unexpected RPC method"),
                }
            }
        }
        let verifier = ChainVerifier::new(Arc::new(TipMovesToCursor {
            reads: AtomicUsize::new(0),
            removed: false,
            fresh_tip_is_cursor: true,
        }));
        let health = verifier.cursor_health(&"aa".repeat(32)).unwrap();
        assert_eq!(health.tip, "aa".repeat(32));
        assert_eq!(health.lag, 0);

        for (removed, fresh_tip_is_cursor) in [(true, true), (false, false)] {
            let verifier = ChainVerifier::new(Arc::new(TipMovesToCursor {
                reads: AtomicUsize::new(0),
                removed,
                fresh_tip_is_cursor,
            }));
            assert!(verifier.cursor_health(&"aa".repeat(32)).is_err());
        }
    }

    #[test]
    fn cursor_health_restarts_when_sampled_tip_is_replaced_before_page() {
        struct ReorgDuringPage {
            reads: AtomicUsize,
        }
        impl Rpc for ReorgDuringPage {
            fn call(&self, method: &str, request: &Value) -> Result<Value> {
                match method {
                    "getInfo" => Ok(json!({"isSynced":true,"isUtxoIndexed":true})),
                    "getBlockDagInfo" => Ok(json!({"networkName":"kaspa-mainnet"})),
                    "getSelectedTipHash" => {
                        let read = self.reads.fetch_add(1, Ordering::SeqCst);
                        Ok(
                            json!({"selectedTipHash":if read == 0 {"bb".repeat(32)} else {"cc".repeat(32)}}),
                        )
                    }
                    "getVirtualChainFromBlock" if request["startHash"] == "aa".repeat(32) => {
                        if self.reads.load(Ordering::SeqCst) == 1 {
                            Ok(json!({"removedChainBlockHashes":[],"addedChainBlockHashes":[]}))
                        } else {
                            Ok(
                                json!({"removedChainBlockHashes":[],"addedChainBlockHashes":["cc".repeat(32)]}),
                            )
                        }
                    }
                    _ => anyhow::bail!("unexpected RPC method"),
                }
            }
        }
        let verifier = ChainVerifier::new(Arc::new(ReorgDuringPage {
            reads: AtomicUsize::new(0),
        }));
        let health = verifier.cursor_health(&"aa".repeat(32)).unwrap();
        assert_eq!(health.tip, "cc".repeat(32));
        assert_eq!(health.lag, 1);
    }

    #[test]
    fn selected_chain_delta_keeps_prior_removed_blocks_after_empty_final_page() {
        struct RemovedOnFirstPage {
            reads: AtomicUsize,
        }
        impl Rpc for RemovedOnFirstPage {
            fn call(&self, method: &str, request: &Value) -> Result<Value> {
                match method {
                    "getInfo" => Ok(json!({"isSynced":true,"isUtxoIndexed":true})),
                    "getBlockDagInfo" => Ok(json!({"networkName":"kaspa-mainnet"})),
                    "getSelectedTipHash" => {
                        let read = self.reads.fetch_add(1, Ordering::SeqCst);
                        Ok(
                            json!({"selectedTipHash":if read == 0 {"bb".repeat(32)} else {"cc".repeat(32)}}),
                        )
                    }
                    "getVirtualChainFromBlock" if request["startHash"] == "aa".repeat(32) => {
                        Ok(json!({
                            "removedChainBlockHashes":["aa".repeat(32)],
                            "addedChainBlockHashes":["cc".repeat(32)]
                        }))
                    }
                    "getVirtualChainFromBlock" if request["startHash"] == "cc".repeat(32) => {
                        Ok(json!({
                            "removedChainBlockHashes":[],"addedChainBlockHashes":[]
                        }))
                    }
                    _ => anyhow::bail!("unexpected RPC method"),
                }
            }
        }
        let verifier = ChainVerifier::new(Arc::new(RemovedOnFirstPage {
            reads: AtomicUsize::new(0),
        }));
        let delta = verifier.selected_chain_delta(&"aa".repeat(32)).unwrap();
        assert_eq!(delta.tip, "cc".repeat(32));
        assert!(delta.removed.contains(&"aa".repeat(32)));
    }

    #[test]
    fn cursor_health_defers_when_bypassed_tip_cannot_be_verified() {
        struct BypassedTip;
        impl Rpc for BypassedTip {
            fn call(&self, method: &str, request: &Value) -> Result<Value> {
                match method {
                    "getInfo" => Ok(json!({"isSynced":true,"isUtxoIndexed":true})),
                    "getBlockDagInfo" => Ok(json!({"networkName":"kaspa-mainnet"})),
                    "getSelectedTipHash" => Ok(json!({"selectedTipHash":"bb".repeat(32)})),
                    "getVirtualChainFromBlock" if request["startHash"] == "aa".repeat(32) => {
                        Ok(json!({
                            "removedChainBlockHashes":[],"addedChainBlockHashes":["cc".repeat(32)]
                        }))
                    }
                    "getVirtualChainFromBlock" if request["startHash"] == "cc".repeat(32) => {
                        Ok(json!({
                            "removedChainBlockHashes":[],"addedChainBlockHashes":[]
                        }))
                    }
                    _ => anyhow::bail!("unexpected RPC method"),
                }
            }
        }
        // The sampled hash was never in the response; a fresh tip read is
        // needed before the newer selected branch may be trusted.
        assert!(
            ChainVerifier::new(Arc::new(BypassedTip))
                .cursor_health(&"aa".repeat(32))
                .unwrap_err()
                .is::<SelectedChainRace>()
        );
    }

    #[test]
    fn cursor_health_restarts_if_a_later_page_removes_its_pagination_cursor() {
        struct PageReorg {
            reads: AtomicUsize,
        }
        impl Rpc for PageReorg {
            fn call(&self, method: &str, request: &Value) -> Result<Value> {
                match method {
                    "getInfo" => Ok(json!({"isSynced":true,"isUtxoIndexed":true})),
                    "getBlockDagInfo" => Ok(json!({"networkName":"kaspa-mainnet"})),
                    "getSelectedTipHash" => Ok(json!({"selectedTipHash":"dd".repeat(32)})),
                    "getVirtualChainFromBlock" if request["startHash"] == "aa".repeat(32) => {
                        if self.reads.fetch_add(1, Ordering::SeqCst) == 0 {
                            Ok(
                                json!({"removedChainBlockHashes":[],"addedChainBlockHashes":["cc".repeat(32)]}),
                            )
                        } else {
                            Ok(
                                json!({"removedChainBlockHashes":[],"addedChainBlockHashes":["dd".repeat(32)]}),
                            )
                        }
                    }
                    "getVirtualChainFromBlock" if request["startHash"] == "cc".repeat(32) => {
                        Ok(json!({
                            "removedChainBlockHashes":["cc".repeat(32)],
                            "addedChainBlockHashes":["dd".repeat(32)]
                        }))
                    }
                    _ => anyhow::bail!("unexpected RPC method"),
                }
            }
        }
        let verifier = ChainVerifier::new(Arc::new(PageReorg {
            reads: AtomicUsize::new(0),
        }));
        let health = verifier.cursor_health(&"aa".repeat(32)).unwrap();
        assert_eq!(health.tip, "dd".repeat(32));
        assert_eq!(health.lag, 1);
    }
}

fn same_utxo(row: &Value, expected: &ChainCell) -> bool {
    let utxo = &row["utxoEntry"];
    let cid = expected.utxo.covenant_id.map(|id| id.to_string());
    utxo["amount"]
        .as_str()
        .and_then(|v| v.parse::<u64>().ok())
        .or_else(|| utxo["amount"].as_u64())
        == Some(expected.utxo.amount)
        && utxo["scriptPublicKey"]["version"] == 0
        && utxo["scriptPublicKey"]["scriptPublicKey"]
            == hex::encode(expected.utxo.script_public_key.script())
        && utxo["blockDaaScore"]
            .as_str()
            .and_then(|v| v.parse::<u64>().ok())
            .or_else(|| utxo["blockDaaScore"].as_u64())
            == Some(expected.utxo.block_daa_score)
        && utxo["isCoinbase"] == false
        && match cid {
            Some(id) => utxo["covenantId"] == id,
            None => utxo["covenantId"].is_null(),
        }
}

fn hex32(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

#[cfg(test)]
#[path = "chain_input_tests.rs"]
mod input_tests;
