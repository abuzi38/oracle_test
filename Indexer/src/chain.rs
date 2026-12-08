//! Bounded accepted-chain capture. Notifications and mempool presence are never proofs.
use anyhow::{Context, Result, ensure};
use kaspa_consensus_core::tx::Transaction;
use oracle_node::chain::rpc::{Rpc, to_native_transaction};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

const MAX_ANCHORS: usize = 32;
const BLOCK_FETCH_CONCURRENCY: usize = 4;
const MAX_REMOVED: usize = 256;
const MAX_BYTES: usize = 8 * 1024 * 1024;
const MAX_MERGE_BLOCKS: usize = 4096;

/// A selected-chain change observed between capture and pre-commit validation.
/// Retrying this result is safe because no cursor or projection change was made.
#[derive(Debug)]
pub enum CaptureRace {
    ReorganizationChanged,
    ReplacementBranchChanged,
}

impl std::fmt::Display for CaptureRace {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ReorganizationChanged => {
                write!(
                    formatter,
                    "reorganization changed during validation; cursor retained"
                )
            }
            Self::ReplacementBranchChanged => {
                write!(
                    formatter,
                    "replacement branch changed during validation; cursor retained"
                )
            }
        }
    }
}

impl std::error::Error for CaptureRace {}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TxMeta {
    pub txid: String,
    pub accepting_block: String,
    pub accepted_at_ms: u64,
    pub acceptance_daa_score: u64,
    pub creation_daa_score: u64,
}

#[derive(Clone, Debug)]
pub struct AcceptedTx {
    pub transaction: Transaction,
    pub meta: TxMeta,
}

#[derive(Clone, Debug)]
pub struct Anchor {
    pub hash: String,
    pub parent: String,
    pub accepted_at_ms: u64,
    pub transactions: Vec<AcceptedTx>,
}

#[derive(Clone, Debug)]
pub struct Batch {
    /// Selected-chain anchors to rewind, in tip-first order.
    pub removed: Vec<String>,
    pub ancestor: String,
    /// Replacement or newly accepted anchors, in ancestor-first order.
    pub anchors: Vec<Anchor>,
    /// More anchors remain after this bounded batch.
    pub more: bool,
}

pub struct Source {
    rpc: Arc<dyn Rpc>,
}
impl Source {
    pub fn new(rpc: Arc<dyn Rpc>) -> Self {
        Self { rpc }
    }

    fn ready(&self) -> Result<()> {
        let info = self.rpc.call("getInfo", &json!({}))?;
        let dag = self.rpc.call("getBlockDagInfo", &json!({}))?;
        ensure!(
            info["isSynced"] == true && dag["networkName"] == "kaspa-mainnet",
            "synchronized mainnet node required"
        );
        Ok(())
    }

    pub fn tip(&self) -> Result<String> {
        self.ready()?;
        hash(&self.rpc.call("getSelectedTipHash", &json!({}))?["selectedTipHash"])
    }

    fn block(&self, id: &str, transactions: bool) -> Result<Value> {
        let response = self.rpc.call(
            "getBlock",
            &json!({"hash":id,"includeTransactions":transactions}),
        )?;
        ensure!(
            serde_json::to_vec(&response)?.len() <= MAX_BYTES,
            "block exceeds 8 MiB capacity"
        );
        let body = &response["block"];
        ensure!(
            body.is_object(),
            "block body unavailable or pruned; cursor retained"
        );
        ensure!(
            hash(&body["verboseData"]["hash"])? == id,
            "block identity differs"
        );
        hash(&body["verboseData"]["selectedParentHash"])?;
        uint(&body["header"]["timestamp"])?;
        uint(&body["header"]["daaScore"])?;
        Ok(body.clone())
    }

    pub fn poll(&mut self, cursor: &str) -> Result<Batch> {
        hash(&json!(cursor))?;
        self.ready()?;
        let response = self.rpc.call(
            "getVirtualChainFromBlock",
            &json!({
                "startHash":cursor,"includeAcceptedTransactionIds":true
            }),
        )?;
        ensure!(
            serde_json::to_vec(&response)?.len() <= MAX_BYTES,
            "accepted response exceeds 8 MiB capacity; cursor retained"
        );
        let removed = hashes(&response["removedChainBlockHashes"])?;
        let added = hashes(&response["addedChainBlockHashes"])?;
        ensure!(
            removed.len() <= MAX_REMOVED,
            "reorganization exceeds 256 anchors; cursor retained"
        );
        let removed_set: BTreeSet<_> = removed.iter().collect();
        ensure!(
            !added.iter().any(|id| removed_set.contains(id)),
            "reorganization paths overlap"
        );
        let mut parent = cursor.to_owned();
        // Validate the entire descending removal path before inspecting new activity.
        for id in &removed {
            ensure!(*id == parent, "removed path does not continue cursor");
            let body = self.block(id, false)?;
            parent = hash(&body["verboseData"]["selectedParentHash"])?;
        }
        ensure!(!removed_set.contains(&parent), "removed path is cyclic");
        ensure!(!added.contains(&parent), "added path overlaps ancestor");
        let groups = response["acceptedTransactionIds"]
            .as_array()
            .context("acceptance groups missing")?;
        let mut accepted = BTreeMap::new();
        let mut all_accepted_ids = BTreeSet::new();
        for group in groups {
            let id = hash(&group["acceptingBlockHash"])?;
            ensure!(
                hashes(&group["acceptedTransactionIds"])?
                    .iter()
                    .all(|txid| all_accepted_ids.insert(txid.clone())),
                "transaction accepted by multiple anchors"
            );
            ensure!(
                accepted
                    .insert(id, hashes(&group["acceptedTransactionIds"])?)
                    .is_none(),
                "duplicate acceptance group"
            );
        }
        ensure!(
            accepted.keys().collect::<BTreeSet<_>>() == added.iter().collect(),
            "incomplete acceptance groups"
        );
        let mut batch = Batch {
            ancestor: parent.clone(),
            more: false,
            removed,
            anchors: vec![],
        };
        let mut batch_bytes = 0;
        let mut body_cache = BTreeMap::<String, Value>::new();
        let mut prefetched = BTreeMap::new();
        for (position, id) in added.iter().take(MAX_ANCHORS).enumerate() {
            if prefetched.is_empty() {
                // Bound concurrent RPCs and retain individual errors until their
                // anchor is actually needed by the byte-limited batch.
                let chunk = added
                    .iter()
                    .take(MAX_ANCHORS)
                    .skip(position)
                    .take(BLOCK_FETCH_CONCURRENCY);
                let source: &Source = self;
                std::thread::scope(|scope| {
                    let handles: Vec<_> = chunk
                        .map(|hash| (hash.clone(), scope.spawn(move || source.block(hash, true))))
                        .collect();
                    for (hash, handle) in handles {
                        let result = handle.join().unwrap_or_else(|_| {
                            Err(anyhow::anyhow!("block fetch worker panicked"))
                        });
                        prefetched.insert(hash, result);
                    }
                });
            }
            let body = prefetched
                .remove(id)
                .context("prefetched anchor missing")??;
            if body_cache.len() < MAX_ANCHORS {
                body_cache.insert(id.clone(), body.clone());
            }
            let actual_parent = hash(&body["verboseData"]["selectedParentHash"])?;
            ensure!(
                actual_parent == parent,
                "selected acceptance parent differs"
            );
            let ids = &accepted[id];
            let wanted: BTreeSet<_> = ids.iter().cloned().collect();
            let mut found = BTreeMap::new();
            let mut bytes = 0;
            inspect(&body, &wanted, &mut found, &mut bytes)?;
            if found.len() != ids.len() {
                let mut related = vec![actual_parent.clone()];
                for key in ["mergeSetBluesHashes", "mergeSetRedsHashes"] {
                    related.extend(hashes(&body["verboseData"][key])?);
                }
                ensure!(
                    related.len() <= MAX_MERGE_BLOCKS,
                    "merge set exceeds 4096 blocks"
                );
                let mut seen = BTreeSet::new();
                for related_id in related {
                    if related_id != *id && seen.insert(related_id.clone()) {
                        let related_body = if let Some(body) = body_cache.get(&related_id) {
                            body.clone()
                        } else {
                            let body = self.block(&related_id, true)?;
                            if body_cache.len() < MAX_ANCHORS {
                                body_cache.insert(related_id.clone(), body.clone());
                            }
                            body
                        };
                        inspect(&related_body, &wanted, &mut found, &mut bytes)?;
                        if found.len() == ids.len() {
                            break;
                        }
                    }
                }
            }
            ensure!(
                found.len() == ids.len(),
                "accepted transaction body missing or pruned; cursor retained"
            );
            if bytes > MAX_BYTES - batch_bytes {
                break;
            }
            let accepted_at_ms = uint(&body["header"]["timestamp"])?;
            let acceptance_daa_score = uint(&body["header"]["daaScore"])?;
            let mut transactions = Vec::with_capacity(ids.len());
            for txid in ids {
                let (raw, creation_daa_score) =
                    found.remove(txid).context("accepted body missing")?;
                let transaction: Transaction = to_native_transaction(&raw)?.try_into()?;
                ensure!(
                    transaction.id().to_string() == *txid,
                    "native accepted transaction identity differs"
                );
                transactions.push(AcceptedTx {
                    transaction,
                    meta: TxMeta {
                        txid: txid.clone(),
                        accepting_block: id.clone(),
                        accepted_at_ms,
                        acceptance_daa_score,
                        creation_daa_score,
                    },
                });
            }
            batch.anchors.push(Anchor {
                hash: id.clone(),
                parent: actual_parent,
                accepted_at_ms,
                transactions,
            });
            parent = id.clone();
            batch_bytes += bytes;
        }
        batch.more = batch.anchors.len() < added.len();
        ensure!(
            !batch.more || !batch.anchors.is_empty(),
            "first acceptance group exceeds batch capacity; cursor retained"
        );
        {
            let fresh = self.rpc.call(
                "getVirtualChainFromBlock",
                &json!({"startHash":cursor,"includeAcceptedTransactionIds":false}),
            )?;
            if hashes(&fresh["removedChainBlockHashes"])? != batch.removed {
                return Err(CaptureRace::ReorganizationChanged.into());
            }
            let fresh_added = hashes(&fresh["addedChainBlockHashes"])?;
            if !fresh_added
                .iter()
                .take(batch.anchors.len())
                .map(String::as_str)
                .eq(batch.anchors.iter().map(|anchor| anchor.hash.as_str()))
            {
                return Err(CaptureRace::ReplacementBranchChanged.into());
            }
        }
        Ok(batch)
    }
}

fn inspect(
    body: &Value,
    wanted: &BTreeSet<String>,
    found: &mut BTreeMap<String, (Value, u64)>,
    bytes: &mut usize,
) -> Result<()> {
    let daa = uint(&body["header"]["daaScore"])?;
    for tx in body["transactions"]
        .as_array()
        .context("block transactions missing")?
    {
        let Some(id) = tx["verboseData"]["transactionId"].as_str() else {
            continue;
        };
        if wanted.contains(id) && !found.contains_key(id) {
            *bytes = bytes
                .checked_add(serde_json::to_vec(tx)?.len())
                .context("group byte overflow")?;
            ensure!(
                *bytes <= MAX_BYTES,
                "acceptance group exceeds 8 MiB capacity; cursor retained"
            );
            found.insert(id.into(), (tx.clone(), daa));
        }
    }
    Ok(())
}

fn hash(v: &Value) -> Result<String> {
    let s = v.as_str().context("hash string required")?;
    ensure!(
        s.len() == 64
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "canonical 32-byte hash required"
    );
    Ok(s.into())
}
fn hashes(v: &Value) -> Result<Vec<String>> {
    let ids = v
        .as_array()
        .context("hash array required")?
        .iter()
        .map(hash)
        .collect::<Result<Vec<_>>>()?;
    ensure!(
        ids.iter().collect::<BTreeSet<_>>().len() == ids.len(),
        "duplicate hash"
    );
    Ok(ids)
}
fn uint(v: &Value) -> Result<u64> {
    if let Some(n) = v.as_u64() {
        return Ok(n);
    }
    let s = v.as_str().context("unsigned integer required")?;
    ensure!(
        !s.is_empty()
            && (s.len() == 1 || !s.starts_with('0'))
            && s.bytes().all(|b| b.is_ascii_digit()),
        "canonical unsigned integer required"
    );
    Ok(s.parse()?)
}
