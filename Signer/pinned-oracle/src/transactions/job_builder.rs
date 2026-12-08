//! Internal JSON extractor transport. No on-chain paid contract or legacy builder.
use crate::protocol;
use anyhow::{Context, Result};
use serde_json::{Value, json};
pub(crate) mod transaction;
/// Produce transport-only metadata for existing HTTP extraction helpers.
/// Public on-chain protocol validation deliberately rejects this shape.
pub fn make_manifest(settings: &Value, key: &str, now: u64, nonce: &str) -> Result<Value> {
    make_collection_manifest(settings, key, now, nonce)
}
pub(crate) fn make_collection_manifest(
    settings: &Value,
    key: &str,
    now: u64,
    nonce: &str,
) -> Result<Value> {
    protocol::hex32(&json!(key))?;
    protocol::hex32(&json!(nonce))?;
    protocol::fields(settings, &["name", "sources", "query_at"], &["output"])?;
    let query_at = protocol::integer(&settings["query_at"], 0, 4_000_000_000 - 300)?;
    let start = query_at.max(now);
    let end = start.checked_add(300).context("query window overflow")?;
    let sources = settings["sources"].as_array().context("sources required")?;
    let manifest = json!({"v":2,"profile":"oracle-http-collection/1","name":settings["name"],"net":"kaspa-mainnet","owner":key,"nonce":nonce,
        "time":{"start":start,"end":end,"step":300,"window":300,"deadline":300},
        "output":settings.get("output").cloned().unwrap_or(json!({"type":"json","unit":"value"})),"sources":sources,
        "policy":{"min":sources.len(),"aggregate":"none","fresh":false}});
    protocol::validate_collection(&manifest)?;
    Ok(manifest)
}
/// Legacy paid transaction construction is intentionally unavailable.
pub fn run(_request: &Value, _compiler: &std::path::Path) -> Result<Value> {
    anyhow::bail!("legacy paid/V4 job builder removed; use the Fifty2 operations")
}
