//! Accepted-DAG discovery and independently reconstructed live authorization.
mod authorization;
mod confirmation;
mod fifty;
mod finality;
#[cfg(test)]
mod finality_tests;
mod limits;
pub use limits::ScanLimits;
pub mod contracts;
pub mod rpc;
mod scanner;
use crate::{
    config::{hex32, now, text, uint},
    storage::Store,
};
use anyhow::{Context, Result, ensure};
use contracts::{TOKEN_ID, address, spk};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::Arc,
};
/// A well-formed chain view changed between independent authoritative RPC reads.
/// Discard the entire candidate scan; this never authorizes skipping validation.
#[derive(Debug)]
pub struct ScanViewChanged {
    pub reason: &'static str,
}
impl std::fmt::Display for ScanViewChanged {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.reason)
    }
}
impl std::error::Error for ScanViewChanged {}

/// Infrastructure failure while validating an otherwise decoded accepted job.
/// Callers must retain the complete scan/cursor and retry, never skip this job.
#[derive(Debug)]
pub struct RetryableJobValidation;
impl std::fmt::Display for RetryableJobValidation {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("accepted job validation infrastructure unavailable; retain cursor")
    }
}
impl std::error::Error for RetryableJobValidation {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reorganization {
    pub removed: Vec<String>,
    pub added: Vec<String>,
    pub ancestor: String,
    pub cursor: String,
}
impl std::fmt::Display for Reorganization {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "selected-chain reorganization requires journal verification"
        )
    }
}
impl std::error::Error for Reorganization {}
#[derive(Debug)]
pub struct Scan {
    pub cursor: String,
    pub events: Vec<Value>,
    pub anchors: Vec<String>,
    pub details: Vec<Value>,
    pub more: bool,
}
struct CachedBlock {
    body: Value,
    bytes: usize,
}

pub struct Chain {
    pub rpc: Arc<dyn rpc::Rpc>,
    pub network: String,
    origins: BTreeMap<String, Value>,
    cache: BTreeMap<String, CachedBlock>,
    limits: ScanLimits,
    order: VecDeque<String>,
    cache_bytes: usize,
}
impl Chain {
    pub fn new(rpc: Arc<dyn rpc::Rpc>, compiler: &std::path::Path) -> Self {
        Self::with_limits(rpc, compiler, ScanLimits::default()).expect("default discovery limits")
    }
    pub fn with_limits(
        rpc: Arc<dyn rpc::Rpc>,
        _compiler: &std::path::Path,
        limits: ScanLimits,
    ) -> Result<Self> {
        limits.validate()?;
        Ok(Self {
            rpc,
            network: "kaspa-mainnet".into(),
            origins: BTreeMap::new(),
            cache: BTreeMap::new(),
            order: VecDeque::new(),
            cache_bytes: 0,
            limits,
        })
    }
    pub fn state(&self) -> Result<Value> {
        let info = self.rpc.call("getInfo", &json!({}))?;
        let dag = self.rpc.call("getBlockDagInfo", &json!({}))?;
        ensure!(
            info["isSynced"] == true
                && info["isUtxoIndexed"] == true
                && dag["networkName"] == self.network,
            "synchronized mainnet node with UTXO index required"
        );
        let delta = now() as i128 * 1000 - uint(&dag["pastMedianTime"])? as i128;
        ensure!(
            (-120000..=600000).contains(&delta),
            "consensus time is stale"
        );
        Ok(dag)
    }
    pub fn header(&self, anchor: &str, selected: bool) -> Result<Value> {
        hex32(&json!(anchor))?;
        if !selected && let Some(cached) = self.cache.get(anchor) {
            let mut header = Self::header_fields(anchor, &cached.body, false)?;
            // Chain membership is mutable and must never escape as live proof.
            header["selected"] = Value::Null;
            return Ok(header);
        }
        let response = self.rpc.call(
            "getBlock",
            &json!({"hash":anchor,"includeTransactions":false}),
        )?;
        ensure!(
            serde_json::to_vec(&response)?.len() <= self.limits.max_response_bytes,
            "header exceeds capacity"
        );
        Self::header_fields(anchor, &response["block"], selected)
    }
    fn header_fields(anchor: &str, block: &Value, selected: bool) -> Result<Value> {
        let b = block;
        let meta = &b["verboseData"];
        ensure!(
            meta.is_object() && meta["hash"] == anchor,
            "block identity differs"
        );
        // Malformed mandatory header fields are not evidence of a moving view.
        let stamp = uint(&b["header"]["timestamp"])?;
        let score = uint(&b["header"]["blueScore"])?;
        if selected {
            if meta["isChainBlock"].as_bool() == Some(false) {
                return Err(ScanViewChanged {
                    reason: "anchor left selected chain",
                }
                .into());
            }
            ensure!(
                meta["isChainBlock"] == true,
                "selected membership boolean missing or invalid"
            );
        }
        Ok(
            json!({"anchor":anchor,"previous_anchor":meta["selectedParentHash"],"accepted_at_ms":stamp,"blue_score":score,"selected":meta["isChainBlock"]}),
        )
    }
}

fn hashes(v: &Value) -> Result<Vec<String>> {
    let a = v.as_array().context("hash array required")?;
    let mut seen = BTreeSet::new();
    let mut result = vec![];
    for h in a {
        let h = hex32(h)?.to_owned();
        ensure!(seen.insert(h.clone()), "duplicate hash");
        result.push(h)
    }
    Ok(result)
}
