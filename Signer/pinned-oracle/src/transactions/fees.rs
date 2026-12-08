//! Shared conservative fee conversion for Fifty2.
use anyhow::{Context, Result, ensure};
use num_traits::ToPrimitive;
use serde_json::Value;
pub(crate) fn recommended_fee_milli(estimate: &Value) -> Result<u64> {
    let raw = &estimate["estimate"]["priorityBucket"]["feerate"];
    ensure!(raw.is_string() || raw.is_number(), "fee estimate missing");
    let rate = crate::protocol::decimal(raw.as_str().unwrap_or(&raw.to_string()))?;
    ensure!(
        rate > num_rational::BigRational::from_integer(0.into()),
        "invalid fee rate"
    );
    (rate * num_rational::BigRational::from_integer(1000.into()))
        .ceil()
        .to_integer()
        .to_u64()
        .context("fee rate overflow")
}
