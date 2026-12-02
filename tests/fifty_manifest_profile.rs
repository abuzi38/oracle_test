use oracle_node::fifty_manifest::*;
use serde_json::{Value, json};
fn settings() -> Value {
    json!({"name":"BTC/USD","query_at":1800000000,"sources":[{"url":"https://api.example.com/data","profile":"get-json/1","select":{"kind":"pointer","path":"/price"},"as":"json","stamp":null}]})
}
const KEY: &str = "1b84c5567b126440995d3ed5aaba0565d71e1834604819ff9c17f5e9d5dd078f";
#[test]
fn new_profile_binds_every_source_and_selection_rule() -> anyhow::Result<()> {
    let manifest = make_manifest(&settings(), KEY, &"22".repeat(32))?;
    assert_eq!(manifest["source_policy"], "random-successful-source");
    assert_eq!(
        legacy_collection_manifest(&manifest)?["sources"],
        manifest["sources"]
    );
    let mut changed = manifest.clone();
    changed["sources"][0]["select"]["path"] = json!("/other");
    assert_ne!(hash(&manifest)?, hash(&changed)?);
    changed["source_policy"] = json!("median");
    assert!(validate(&changed).is_err());
    Ok(())
}
#[test]
fn unsafe_sources_unknown_controls_and_duplicates_fail() -> anyhow::Result<()> {
    let mut s = settings();
    s["interval_seconds"] = json!(60);
    assert!(make_manifest(&s, KEY, &"22".repeat(32)).is_err());
    let mut s = settings();
    s["sources"][0]["url"] = json!("https://127.0.0.1/api");
    assert!(make_manifest(&s, KEY, &"22".repeat(32)).is_err());
    let mut s = settings();
    let source = s["sources"][0].clone();
    s["sources"].as_array_mut().unwrap().push(source);
    assert!(make_manifest(&s, KEY, &"22".repeat(32)).is_err());
    assert!(make_manifest(&settings(), KEY, &"00".repeat(32)).is_err());
    Ok(())
}

#[test]
fn legacy_fifty1_is_not_a_supported_manifest() -> anyhow::Result<()> {
    let manifest = make_manifest(&settings(), KEY, &"22".repeat(32))?;
    assert_eq!(manifest["profile"], "oracle-fifty-atomic/2");
    let mut legacy = manifest.clone();
    legacy["profile"] = json!("oracle-fifty-atomic/1");
    assert!(validate(&legacy).is_err());
    let mut request = settings();
    request["profile"] = json!("oracle-fifty-atomic/1");
    assert!(make_manifest(&request, KEY, &"22".repeat(32)).is_err());
    Ok(())
}
