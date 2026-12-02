//! Transport metadata has no paid contract and cannot enter the on-chain wire.
use oracle_node::{job_builder, protocol};
use serde_json::json;
#[test]
fn http_transport_contains_no_legacy_payment_or_covenant_policy() -> anyhow::Result<()> {
    let metadata = job_builder::make_manifest(
        &json!({"name":"Exact source value","query_at":1800000000,"sources":[{"url":"https://api.example.com/data","profile":"get-json/1","select":{"kind":"pointer","path":"/value"},"as":"json","stamp":null}]}),
        "1b84c5567b126440995d3ed5aaba0565d71e1834604819ff9c17f5e9d5dd078f",
        1800000000,
        &"11".repeat(32),
    )?;
    assert_eq!(metadata["profile"], "oracle-http-collection/1");
    for field in ["payment", "pledge", "budget"] {
        assert!(metadata.get(field).is_none());
    }
    assert!(protocol::validate(&metadata).is_err());
    assert!(protocol::pack_job(&metadata).is_err());
    Ok(())
}
#[test]
fn legacy_paid_builder_operations_are_unavailable() {
    for operation in [
        "make-manifest",
        "programs",
        "prepare-create",
        "prepare-refund",
        "finalize",
        "token-address",
    ] {
        assert!(
            job_builder::run(
                &json!({"operation":operation}),
                std::path::Path::new("unused")
            )
            .is_err()
        );
    }
}
