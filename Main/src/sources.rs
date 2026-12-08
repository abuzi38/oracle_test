//! Narrow Fifty2/Fifty3 source collection boundary.
use anyhow::{Context, Result, ensure};
use oracle_node::http::{Cancellation, HttpWorker};
use serde_json::{Value, json};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Observation {
    pub manifest_hash: String,
    pub query_at: u64,
    pub collected_at: u64,
    pub selected_source_index: usize,
    pub selected_value: String,
}

impl Observation {
    /// Validate the pinned collector result before it can enter the financial journal.
    pub fn from_collected(manifest: &Value, now: u64, result: Value) -> Result<Self> {
        oracle_node::fifty_manifest::validate(manifest)?;
        let query_at = manifest["query_at"]
            .as_u64()
            .context("query time missing")?;
        ensure!(now >= query_at, "query is not due");
        let source_count = manifest["sources"]
            .as_array()
            .context("sources missing")?
            .len();
        ensure!((1..=3).contains(&source_count), "invalid source count");
        let hash = oracle_node::fifty_manifest::hash(manifest)?;
        ensure!(
            result["manifest_hash"] == hash,
            "collected manifest hash differs"
        );
        ensure!(
            result["query_at"].as_u64() == Some(query_at),
            "collected query time differs"
        );
        let collected_at = result["collected_at"]
            .as_u64()
            .context("collection timestamp missing")?;
        ensure!(collected_at >= query_at, "collection precedes query time");
        let selected_source_index = result["selected_source_index"]
            .as_u64()
            .context("selected source index missing")?;
        ensure!(
            selected_source_index < source_count as u64,
            "selected source index out of bounds"
        );
        let selected_value = result["selected_value"]
            .as_str()
            .context("selected decimal missing")?;
        oracle_node::fifty::parse_decimal(selected_value)?;
        Ok(Self {
            manifest_hash: hash,
            query_at,
            collected_at,
            selected_source_index: selected_source_index as usize,
            selected_value: selected_value.into(),
        })
    }

    pub fn as_value(&self) -> Value {
        json!({
            "manifest_hash": self.manifest_hash,
            "query_at": self.query_at,
            "collected_at": self.collected_at,
            "selected_source_index": self.selected_source_index,
            "selected_value": self.selected_value,
        })
    }
}

/// Calls the pinned bounded collector. Errors retain their original category.
pub fn collect(
    manifest: &Value,
    now: u64,
    http: &HttpWorker,
    cancel: &Cancellation,
) -> Result<Observation> {
    collect_with(manifest, now, || {
        http.collect_fifty(manifest, Some(now), cancel)
    })
}

/// Injectable collection boundary for offline tests; production uses `collect`.
pub fn collect_with(
    manifest: &Value,
    now: u64,
    fetch: impl FnOnce() -> Result<Value>,
) -> Result<Observation> {
    oracle_node::fifty_manifest::validate(manifest)?;
    let query_at = manifest["query_at"]
        .as_u64()
        .context("query time missing")?;
    ensure!(now >= query_at, "query is not due");
    Observation::from_collected(manifest, now, fetch()?)
}
