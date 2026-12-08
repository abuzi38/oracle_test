//! Contract-profile wall-clock readiness; retry scheduling keeps its own Instant clock.
use crate::transactions::fifty::ChainCell;
use anyhow::Result;
use argent_runtime::ArtifactValue;
pub(crate) fn server_clock_due(job: &ChainCell) -> Result<bool> {
    let query_at = match job.state.get("queryAt") {
        Some(ArtifactValue::Int(value)) => u64::try_from(*value)?,
        _ => anyhow::bail!("Fifty query time missing"),
    };
    Ok(std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_millis()
        >= u128::from(query_at))
}
