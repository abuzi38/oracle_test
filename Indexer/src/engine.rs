//! Sequential recognition within each accepted anchor, committed atomically.
use crate::{
    chain::Anchor,
    protocol::Recognizer,
    store::{JobUpdate, Store},
};
use anyhow::{Result, ensure};
use serde_json::Value;
use std::collections::BTreeSet;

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
    let mut current = store.tracked_jobs()?;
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
        let found = recognizer.recognize(&accepted.transaction, &accepted.meta, &current)?;
        overlay(&mut current, &found)?;
        updates.extend(found);
    }
    let count = updates.len();
    store.apply_anchor(&anchor.hash, &updates)?;
    Ok(count)
}
