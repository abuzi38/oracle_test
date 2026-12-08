//! Read-only accepted-DAG proof for a durable transaction ID.
use anyhow::{Context, Result, ensure};
use oracle_node::chain::rpc::Rpc;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

const MAX_BRANCH: usize = 8192;
const MAX_BATCHES: usize = 4096;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ChainAcceptance {
    pub accepting_block: String,
    pub acceptance_daa_score: u64,
}

/// A missing match is unresolved, never proof that submission did not happen.
pub fn find_accepted(rpc: &dyn Rpc, anchor: &str, txid: &str) -> Result<Option<ChainAcceptance>> {
    ensure!(
        hash32(anchor) && hash32(txid),
        "invalid acceptance lookup hash"
    );
    let first = scan(rpc, anchor, txid)?;
    let Some(block) = first else { return Ok(None) };
    ensure!(
        scan(rpc, anchor, txid)?.as_deref() == Some(&block),
        "acceptance branch changed during verification"
    );
    let details = rpc.call(
        "getBlock",
        &json!({"hash":block,"includeTransactions":false}),
    )?;
    let daa = decimal(&details["block"]["header"]["daaScore"])?;
    ensure!(daa > 0, "accepted block DAA missing");
    Ok(Some(ChainAcceptance {
        accepting_block: block,
        acceptance_daa_score: daa,
    }))
}

fn scan(rpc: &dyn Rpc, anchor: &str, txid: &str) -> Result<Option<String>> {
    let response = rpc.call("getSelectedTipHash", &json!({}))?;
    let tip = response["selectedTipHash"]
        .as_str()
        .context("selected tip missing")?;
    ensure!(hash32(tip), "invalid selected tip");
    let mut cursor = anchor.to_owned();
    let mut found = None;
    for _ in 0..MAX_BATCHES {
        if cursor == tip {
            return Ok(found);
        }
        let value = rpc.call(
            "getVirtualChainFromBlock",
            &json!({
                "startHash":cursor,"includeAcceptedTransactionIds":true
            }),
        )?;
        let (next, accepted, removed) = scan_batch(&value, txid)?;
        if removed.iter().any(|block| found.as_ref() == Some(block)) {
            found = None;
        }
        if let Some(accepted) = accepted {
            found = Some(accepted);
        }
        let next = next.context("accepted chain scan did not reach selected tip")?;
        ensure!(next != cursor, "accepted chain scan did not advance");
        cursor = next;
    }
    anyhow::bail!("accepted chain scan exceeded batch budget")
}

fn scan_batch(value: &Value, txid: &str) -> Result<(Option<String>, Option<String>, Vec<String>)> {
    ensure!(
        serde_json::to_vec(&value)?.len() <= 8 * 1024 * 1024,
        "acceptance response too large"
    );
    let added = hashes(&value["addedChainBlockHashes"])?;
    let removed = hashes(&value["removedChainBlockHashes"])?;
    ensure!(
        added.len() <= MAX_BRANCH && removed.len() <= MAX_BRANCH,
        "acceptance branch too long"
    );
    let groups = value["acceptedTransactionIds"]
        .as_array()
        .context("accepted transaction groups missing")?;
    ensure!(
        groups.len() == added.len(),
        "accepted transaction groups incomplete"
    );
    let added_set: BTreeSet<_> = added.iter().cloned().collect();
    ensure!(
        added_set.len() == added.len(),
        "duplicate selected branch hash"
    );
    let mut mapped = BTreeMap::new();
    let mut all_ids = BTreeSet::new();
    for group in groups {
        let block = group["acceptingBlockHash"]
            .as_str()
            .context("accepting block missing")?;
        ensure!(
            added_set.contains(block),
            "accepted group outside selected branch"
        );
        let ids = hashes(&group["acceptedTransactionIds"])?;
        ensure!(
            ids.iter().all(|id| all_ids.insert(id.clone())),
            "duplicate accepted transaction"
        );
        ensure!(
            mapped.insert(block.to_owned(), ids).is_none(),
            "duplicate accepted group"
        );
    }
    ensure!(mapped.len() == added.len(), "accepted groups incomplete");
    let accepted = added
        .iter()
        .find(|block| mapped[*block].iter().any(|id| id == txid))
        .cloned();
    Ok((added.last().cloned(), accepted, removed))
}

fn hashes(value: &Value) -> Result<Vec<String>> {
    value
        .as_array()
        .context("hash list missing")?
        .iter()
        .map(|value| {
            let hash = value.as_str().context("hash item missing")?;
            ensure!(hash32(hash), "invalid branch hash");
            Ok(hash.to_owned())
        })
        .collect()
}

fn decimal(value: &Value) -> Result<u64> {
    value
        .as_str()
        .and_then(|v| v.parse().ok())
        .or_else(|| value.as_u64())
        .context("DAA score missing or invalid")
}

fn hash32(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}
