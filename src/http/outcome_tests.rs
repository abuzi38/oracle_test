use super::*;
struct Failure {
    panic: bool,
}
impl Transport for Failure {
    fn fetch(&self, _: Request, _: Instant) -> std::result::Result<Response, FetchError> {
        assert!(!self.panic, "controlled infrastructure failure");
        Err(FetchError("fetch_failed"))
    }
}
fn manifest() -> Value {
    crate::fifty_manifest::make_manifest(
        &json!({"name":"outcome","query_at":1_000_000_000,
        "sources":[{"url":"https://api.example.com/value","profile":"get-json/1",
        "select":{"kind":"pointer","path":"/price"},"as":"json","stamp":null}]}),
        "79be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798",
        &"11".repeat(32),
    )
    .unwrap()
}
#[test]
fn only_completed_source_failure_has_terminal_outcome() -> Result<()> {
    let worker = HttpWorker::with_transport(json!({}), Arc::new(Failure { panic: false }))?;
    let failed = worker
        .collect_fifty(&manifest(), Some(1_000_000_000), &Cancellation::default())
        .unwrap_err();
    assert!(failed.is::<NoValidNumericSources>());
    let cancellation = Cancellation::default();
    cancellation.cancel();
    let cancelled = worker
        .collect_fifty(&manifest(), Some(1_000_000_000), &cancellation)
        .unwrap_err();
    assert!(!cancelled.is::<NoValidNumericSources>());
    let worker = HttpWorker::with_transport(json!({}), Arc::new(Failure { panic: true }))?;
    let infrastructure = worker
        .collect_fifty(&manifest(), Some(1_000_000_000), &Cancellation::default())
        .unwrap_err();
    assert!(!infrastructure.is::<NoValidNumericSources>());
    Ok(())
}
#[test]
fn source_attempt_timeout_remains_operator_configurable() {
    let mut limits = HttpLimits::default();
    for value in [1, 3000, 10000, 30000, 31000] {
        limits.attempt_timeout_ms = value;
        assert!(limits.validate().is_ok());
    }
    limits.attempt_timeout_ms = 0;
    assert!(limits.validate().is_err());
}

struct BusyDns;
impl Transport for BusyDns {
    fn fetch(&self, _: Request, _: Instant) -> std::result::Result<Response, FetchError> {
        Err(FetchError("dns_busy"))
    }
}
#[test]
fn local_http_and_dns_capacity_exhaustion_never_terminally_rejects_job() -> Result<()> {
    let mut worker = HttpWorker::with_transport(json!({}), Arc::new(Failure { panic: false }))?;
    worker.limits.attempt_timeout_ms = 5;
    worker.slots = Arc::new(Slots::new(1));
    let _held = worker
        .slots
        .acquire_cancellable(
            Instant::now() + Duration::from_secs(1),
            &Cancellation::default(),
        )
        .unwrap();
    let unavailable = worker
        .collect_fifty(&manifest(), Some(1_000_000_000), &Cancellation::default())
        .unwrap_err();
    assert!(!unavailable.is::<NoValidNumericSources>());
    assert!(unavailable.is::<outcome::CollectionInfrastructureUnavailable>());
    let worker = HttpWorker::with_transport(json!({}), Arc::new(BusyDns))?;
    let unavailable = worker
        .collect_fifty(&manifest(), Some(1_000_000_000), &Cancellation::default())
        .unwrap_err();
    assert!(!unavailable.is::<NoValidNumericSources>());
    assert!(unavailable.is::<outcome::CollectionInfrastructureUnavailable>());
    Ok(())
}
