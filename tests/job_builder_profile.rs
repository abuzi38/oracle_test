//! New job creation profile; offline and without wallet or RPC access.
use anyhow::Result;
use oracle_node::job_builder::{make_manifest, validate_payment};
use serde_json::{Value, json};
const NOW: u64 = 1_800_000_000;
const KEY: &str = "1b84c5567b126440995d3ed5aaba0565d71e1834604819ff9c17f5e9d5dd078f";
fn settings(query: u64) -> Value {
    json!({"name":"Exact source value","query_at":query,"sources":[{"url":"https://api.example.com/data","profile":"get-json/1","select":{"kind":"pointer","path":"/value"},"as":"json","stamp":null}]})
}
fn manifest() -> Result<Value> {
    make_manifest(&settings(NOW), KEY, NOW, &"11".repeat(32))
}
#[test]
fn past_present_and_future_queries_preserve_one_shot_semantics() -> Result<()> {
    for query in [0, NOW - 3600, NOW, NOW + 3600] {
        let manifest = make_manifest(&settings(query), KEY, NOW, &"11".repeat(32))?;
        let start = query.max(NOW);
        assert_eq!(
            manifest["time"],
            json!({"start":start,"end":start+300,"step":300,"window":300,"deadline":300})
        );
        assert_eq!(manifest["payment"]["profile"], "orakel-paid-job/2");
        validate_payment(&manifest)?;
    }
    Ok(())
}
#[test]
fn old_creation_controls_are_rejected_instead_of_translated() {
    for (field, value) in [
        ("delay_seconds", json!(0)),
        ("duration_seconds", json!(300)),
        ("interval_seconds", json!(300)),
        ("end_at", json!(NOW + 300)),
        ("rounds", json!(1)),
    ] {
        let mut settings = settings(NOW);
        settings[field] = value;
        assert!(
            make_manifest(&settings, KEY, NOW, &"11".repeat(32)).is_err(),
            "old field {field}"
        );
    }
}
#[test]
fn old_payment_or_value_conversion_cannot_be_compiled() -> Result<()> {
    let mut old = manifest()?;
    old["payment"]["profile"] = json!("orakel-paid-job/1");
    assert!(validate_payment(&old).is_err());
    let mut converted = settings(NOW);
    converted["output"] = json!({"type":"decimal","unit":"USD","scale":8});
    converted["sources"][0]["as"] = json!("decimal-string");
    assert!(make_manifest(&converted, KEY, NOW, &"11".repeat(32)).is_err());
    let mut aggregated = manifest()?;
    aggregated["policy"]["aggregate"] = json!("median");
    assert!(validate_payment(&aggregated).is_err());
    Ok(())
}
#[test]
fn handwritten_single_query_windows_are_allowed_but_repeated_intervals_are_rejected() -> Result<()>
{
    for duration in [1, 60, 300, 3600] {
        let mut job = manifest()?;
        job["time"] = json!({"start":NOW,"end":NOW+duration,"step":duration,"window":duration,"deadline":duration});
        validate_payment(&job)?;
        job["time"]["end"] = json!(NOW + duration + 1);
        assert!(validate_payment(&job).is_err());
    }
    Ok(())
}
#[test]
fn source_amount_and_precision_are_not_configurable_by_the_job_builder() -> Result<()> {
    let configured = settings(NOW);
    let job = make_manifest(&configured, KEY, NOW, &"11".repeat(32))?;
    assert_eq!(job["sources"], configured["sources"]);
    assert_eq!(job["output"], json!({"type":"json","unit":"value"}));
    assert_eq!(
        job["policy"],
        json!({"min":1,"aggregate":"none","fresh":false})
    );
    Ok(())
}
