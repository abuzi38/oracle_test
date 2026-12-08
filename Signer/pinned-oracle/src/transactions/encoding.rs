//! Canonical fixed-width integers for the pinned contract wire format.
use anyhow::{Result, ensure};
use kaspa_txscript::{deserialize_i64, serialize_i64};

pub(crate) fn encode_i64(v: i64) -> Result<Vec<u8>> {
    Ok(serialize_i64(v, Some(8))?.to_vec())
}
pub(crate) fn decode_i64(raw: &[u8]) -> Result<i64> {
    ensure!(raw.len() == 8, "integer width");
    let n = deserialize_i64(raw, false)?;
    ensure!(encode_i64(n)? == raw, "noncanonical integer");
    Ok(n)
}
