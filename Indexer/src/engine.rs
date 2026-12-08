//! Sequential recognition within each accepted anchor, committed atomically.
use crate::{
    chain::Anchor,
    protocol::Recognizer,
    store::{JobUpdate, Store},
};
use anyhow::{Result, ensure};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
pub struct HeadIndex(BTreeMap<(String, u32), String>);
impl HeadIndex {
    pub fn insert(&mut self, txid: String, index: u32, id: String) {
        self.0.insert((txid, index), id);
    }
    pub fn remove(&mut self, txid: &str, index: u32) {
        self.0.remove(&(txid.to_owned(), index));
    }
    pub fn lookup(&self, txid: &str, index: u32) -> Option<&str> {
        self.0.get(&(txid.to_owned(), index)).map(String::as_str)
    }
}
fn point(row: &Value) -> Result<(String, u32)> {
    let cell: oracle_node::fifty::ChainCell = serde_json::from_value(row["_cell"].clone())?;
    Ok((
        cell.outpoint.transaction_id.to_string(),
        cell.outpoint.index,
    ))
}

/// Apply protocol updates to an in-memory view so later transactions in the
/// same acceptance group see earlier transitions before the SQL commit.
pub fn overlay(current: &mut Vec<Value>, updates: &[JobUpdate]) -> Result<()> {
    for update in updates {
        match update {
            JobUpdate::Upsert { id, value } => {
                ensure!(value["id"] == *id, "job update ID differs from projection");
                if let Some(row) = current.iter_mut().find(|row| row["id"] == *id) {
                    *row = value.clone();
                } else {
                    current.push(value.clone());
                }
            }
            JobUpdate::Remove { id } => current.retain(|row| row["id"] != *id),
        }
    }
    Ok(())
}

pub fn apply_anchor(store: &mut Store, recognizer: &Recognizer, anchor: &Anchor) -> Result<usize> {
    ensure!(
        store.cursor()?.as_deref() == Some(anchor.parent.as_str()),
        "acceptance parent differs from saved cursor"
    );
    let mut current = BTreeMap::new();
    let mut heads = HeadIndex::default();
    for row in store.tracked_jobs()? {
        let id = row["id"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("stored job ID missing"))?
            .to_owned();
        let (txid, index) = point(&row)?;
        ensure!(
            heads.lookup(&txid, index).is_none(),
            "duplicate tracked outpoint"
        );
        heads.insert(txid, index, id.clone());
        current.insert(id, row);
    }
    let mut known: BTreeSet<String> = current.keys().cloned().collect();
    let mut updates = Vec::new();
    let mut seen = BTreeSet::new();
    for accepted in &anchor.transactions {
        ensure!(
            accepted.meta.accepting_block == anchor.hash
                && accepted.meta.accepted_at_ms == anchor.accepted_at_ms
                && accepted.meta.txid == accepted.transaction.id().to_string(),
            "accepted transaction metadata differs from anchor"
        );
        ensure!(
            seen.insert(accepted.meta.txid.clone()),
            "duplicate accepted transaction"
        );
        let candidates: BTreeSet<String> = accepted
            .transaction
            .inputs
            .iter()
            .filter_map(|input| {
                heads
                    .lookup(
                        &input.previous_outpoint.transaction_id.to_string(),
                        input.previous_outpoint.index,
                    )
                    .map(str::to_owned)
            })
            .collect();
        let rows: Vec<Value> = candidates
            .iter()
            .filter_map(|id| current.get(id).cloned())
            .collect();
        let found = recognizer.recognize_candidates(
            &accepted.transaction,
            &accepted.meta,
            &rows,
            &known,
        )?;
        for update in &found {
            let id = match update {
                JobUpdate::Upsert { id, .. } | JobUpdate::Remove { id } => id,
            };
            known.remove(id);
            if let Some(old) = current.remove(id) {
                let (txid, index) = point(&old)?;
                heads.remove(&txid, index);
            }
            if let JobUpdate::Upsert { value, .. } = update {
                let (txid, index) = point(value)?;
                ensure!(
                    heads.lookup(&txid, index).is_none(),
                    "duplicate tracked outpoint"
                );
                heads.insert(txid, index, id.clone());
                current.insert(id.clone(), value.clone());
                known.insert(id.clone());
            }
        }
        updates.extend(found);
    }
    let count = updates.len();
    store.apply_anchor(&anchor.hash, &updates)?;
    for update in &updates {
        if let JobUpdate::Upsert { id, value } = update {
            if value["genesis_txid"] == value["last_seen"]["txid"] {
                let timestamp_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis();
                eprintln!(
                    "{}",
                    serde_json::json!({"event":"oracle_job_stage", "job_id":id, "stage":"indexed", "timestamp_ms":timestamp_ms, "txid":value["genesis_txid"]})
                );
            }
        }
    }
    Ok(count)
}
