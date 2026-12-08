//! Accepted-chain and live-input gates before Oracle signing.
use crate::indexer::JobRecord;
use anyhow::{Context, Result, ensure};
use oracle_node::{
    chain::{contracts::address, rpc::Rpc},
    fifty::{self, ChainCell},
};
use serde_json::{Value, json};
use std::{collections::HashSet, sync::Arc};

const MAX_CURSOR_LAG: usize = 4096;
const MAX_UTXOS_PER_ADDRESS: usize = 10_000;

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
        ensure!(
            delta.removed.is_empty(),
            "Indexer cursor left selected chain"
        );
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
        ensure!(
            !added.is_empty() && added.len() <= MAX_CURSOR_LAG,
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
        let mut removed = std::collections::BTreeSet::new();
        let removed_page = chain["removedChainBlockHashes"]
            .as_array()
            .context("removed chain page missing")?;
        ensure!(
            removed_page.len() <= MAX_CURSOR_LAG,
            "removed chain page exceeds bound"
        );
        for value in removed_page {
            let hash = value.as_str().context("removed block hash missing")?;
            ensure!(hex32(hash), "invalid removed block hash");
            removed.insert(hash.to_owned());
        }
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
        let sampled_tip = self.rpc.call("getSelectedTipHash", &json!({}))?["selectedTipHash"]
            .as_str()
            .context("selected tip missing")?
            .to_owned();
        ensure!(hex32(&sampled_tip), "invalid selected tip");
        let mut current = cursor.to_owned();
        let mut removed = std::collections::BTreeSet::new();
        let mut seen = std::collections::BTreeSet::new();
        let mut lag: usize = 0;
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
            for block in removed_page {
                let hash = block.as_str().context("removed block hash missing")?;
                ensure!(
                    hex32(hash) && removed.insert(hash.to_owned()),
                    "invalid or duplicate removed block hash"
                );
            }
            let added = chain["addedChainBlockHashes"]
                .as_array()
                .context("added chain path missing")?;
            if added.is_empty() {
                ensure!(removed.is_empty(), "selected chain did not advance to tip");
                let fresh_tip = self.rpc.call("getSelectedTipHash", &json!({}))?["selectedTipHash"]
                    .as_str()
                    .context("fresh selected tip missing")?
                    .to_owned();
                ensure!(
                    fresh_tip == current,
                    "selected chain did not advance to tip"
                );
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
            if reached {
                break;
            }
        }
        let tip = current;
        Ok(ChainDelta { tip, lag, removed })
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
        let job = self
            .live_cell(&record.cell)?
            .context("job head is no longer live")?;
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
        let mut seen = HashSet::new();
        for input in inputs {
            ensure!(seen.insert(input.outpoint), "duplicate prepared input");
            ensure!(
                self.live_cell(input)?.is_some(),
                "prepared input was spent or changed"
            );
        }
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
