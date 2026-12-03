//! Completed source failure is terminal; cancellation and local faults are not.
#[derive(Debug)]
pub struct NoValidNumericSources;
impl std::fmt::Display for NoValidNumericSources {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("no valid numeric sources after bounded collection")
    }
}
impl std::error::Error for NoValidNumericSources {}

#[derive(Debug)]
pub(super) struct CollectionInfrastructureUnavailable;
impl std::fmt::Display for CollectionInfrastructureUnavailable {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("local source collection infrastructure unavailable")
    }
}
impl std::error::Error for CollectionInfrastructureUnavailable {}

pub(super) fn completed_failure(observations: &[serde_json::Value]) -> anyhow::Error {
    if observations.iter().any(|observation| {
        matches!(
            observation["error"].as_str(),
            Some("http_budget_unavailable" | "dns_busy" | "cancelled")
        )
    }) {
        CollectionInfrastructureUnavailable.into()
    } else {
        NoValidNumericSources.into()
    }
}
