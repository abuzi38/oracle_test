//! Current single-query JSON source selection, integrity checks and timestamp bounds.
use oracle_node::protocol;
use serde_json::{Value, json};
const TARGET: u64 = 1_800_000_000;
fn manifest(source: Value) -> Value {
    oracle_node::job_builder::make_manifest(
        &json!({"name":"Exact source","query_at":TARGET,"sources":[source]}),
        "1b84c5567b126440995d3ed5aaba0565d71e1834604819ff9c17f5e9d5dd078f",
        TARGET,
        &"22".repeat(32),
    )
    .unwrap()
}
fn source() -> Value {
    json!({"url":"https://api.example.com/data","profile":"get-json/1","select":{"kind":"pointer","path":"/price"},"as":"json","stamp":null})
}
fn extract(source: Value, body: &str) -> anyhow::Result<Value> {
    protocol::extract_bytes(&manifest(source), 0, body.as_bytes(), TARGET)
}
#[test]
fn exact_json_types_are_returned_without_conversion() {
    for token in [
        "1.230000000000000000e-18",
        "-0.000",
        "true",
        "null",
        r#""001.2300""#,
        r#"[1.2300, false, null]"#,
        r#"{"b":2.00,"a":"value"}"#,
    ] {
        let body = format!("{{\"price\":{token},\"unselected\":\"secret\"}}");
        let answer = extract(source(), &body).unwrap();
        assert_eq!(answer["value"], token);
        assert!(!answer.to_string().contains("secret"));
        assert_eq!(answer["source_age_known"], false);
    }
}
#[test]
fn pointer_root_arrays_and_escaped_keys_are_exact_and_missing_paths_fail() {
    let body = r#"{"a/b":{"~key":[{"value":1.2300},null]}}"#;
    for (path, expected) in [
        ("", body),
        ("/a~1b/~0key/0/value", "1.2300"),
        ("/a~1b/~0key/1", "null"),
    ] {
        let mut s = source();
        s["select"]["path"] = json!(path);
        assert_eq!(extract(s, body).unwrap()["value"], expected);
    }
    for path in [
        "/a~1b/~0key/2",
        "/a~1b/~0key/01",
        "/a~1b/~0key/-",
        "/missing",
    ] {
        let mut s = source();
        s["select"]["path"] = json!(path);
        assert!(extract(s, body).is_err(), "{path}");
    }
    for body in [
        r#"{"price":1,"price":2}"#,
        r#"{"price":NaN}"#,
        "{\"price\":1} trailing",
    ] {
        assert!(extract(source(), body).is_err());
    }
}
#[test]
fn checks_compare_exact_values_and_reject_failed_or_missing_checks() {
    let mut s = source();
    s["checks"] = json!([{"path":"/status","eq":{"ok":true,"code":1}}]);
    assert!(
        extract(
            s.clone(),
            r#"{"price":0.00,"status":{"code":1.00,"ok":true}}"#
        )
        .is_ok()
    );
    assert!(extract(s.clone(), r#"{"price":0,"status":{"code":2,"ok":true}}"#).is_err());
    assert!(extract(s, r#"{"price":0}"#).is_err());
    let huge = protocol::loads(b"1e9999").unwrap();
    assert!(!protocol::json_equal(&huge, &huge));
}
#[test]
fn timestamp_formats_preserve_provenance_and_enforce_age_and_future_bounds() {
    for (format, value, expected) in [
        ("s", json!(TARGET), TARGET.to_string()),
        (
            "ms",
            json!(TARGET * 1000 + 123),
            format!("{}/1000", TARGET * 1000 + 123),
        ),
        (
            "rfc3339",
            json!("2027-01-15T08:00:00.123Z"),
            format!("{}/1000", TARGET * 1000 + 123),
        ),
    ] {
        let mut s = source();
        s["stamp"] = json!({"path":"/at","format":format});
        let result = extract(s, &json!({"price":true,"at":value}).to_string()).unwrap();
        assert_eq!(result["source_time"], expected);
        assert_eq!(result["source_stamp"], value);
        assert_eq!(result["source_age_known"], true);
    }
    let mut s = source();
    s["stamp"] = json!({"path":"/at","format":"s"});
    for at in [TARGET - 301, TARGET + 301] {
        assert!(extract(s.clone(), &json!({"price":1,"at":at}).to_string()).is_err());
    }
    for at in [TARGET - 300, TARGET + 300] {
        assert!(extract(s.clone(), &json!({"price":1,"at":at}).to_string()).is_ok());
    }
    assert!(extract(s, r#"{"price":1}"#).is_err());
    assert!(protocol::timestamp(&json!("2027-01-15T08:00:00-00:00"), "rfc3339").is_err());
    assert!(protocol::timestamp(&json!("2027-01-15T08:00:60Z"), "rfc3339").is_err());
}
#[test]
fn date_stamps_are_bounded_without_claiming_precise_age() {
    let mut s = source();
    s["stamp"] = json!({"path":"/at","format":"date","max_days":1});
    let result = extract(s.clone(), r#"{"price":1,"at":"2027-01-15"}"#).unwrap();
    assert_eq!(result["source_age_known"], false);
    for date in ["2027-01-13", "2027-01-16", "2027-02-31"] {
        assert!(extract(s.clone(), &json!({"price":1,"at":date}).to_string()).is_err());
    }
}
#[test]
fn obsolete_profiles_and_conversions_are_rejected_at_source_boundary() {
    for profile in ["get-raw/1", "post-raw/1", "get-json/2"] {
        let mut s = source();
        s["profile"] = json!(profile);
        assert!(protocol::source_validate(&s).is_err());
    }
    for kind in ["number", "decimal-string", "raw", "bool", "enum"] {
        let mut s = source();
        s["as"] = json!(kind);
        assert!(protocol::source_validate(&s).is_err());
    }
    for selector in [
        json!({"kind":"raw"}),
        json!({"kind":"row","array":"/rows","where":[{"path":"/id","eq":1}],"path":"/value"}),
        json!({"kind":"series","times":"/times","values":"/values","pick":"exact","format":"s"}),
    ] {
        let mut s = source();
        s["select"] = selector;
        assert!(protocol::source_validate(&s).is_err());
    }
    for field in ["mul", "div", "add"] {
        let mut s = source();
        s[field] = json!("1");
        assert!(protocol::source_validate(&s).is_err());
    }
    let mut s = source();
    s["stamp"] = json!({"path":"/at","format":"s","scope":"selected"});
    assert!(protocol::source_validate(&s).is_err());
}
#[test]
fn post_json_and_source_limits_are_validated_before_network_use() {
    let mut s = source();
    s["profile"] = json!("post-json/1");
    s["body"] = json!(r#"{"request":1}"#);
    protocol::source_validate(&s).unwrap();
    s["body"] = json!(r#"{"request":1,"request":2}"#);
    assert!(protocol::source_validate(&s).is_err());
    s = source();
    s["body"] = json!("{}");
    assert!(protocol::source_validate(&s).is_err());
    s = source();
    s["limit"] = json!(10);
    assert!(extract(s, r#"{"price":100}"#).is_err());
    let job = manifest(source());
    assert!(protocol::extract_bytes(&job, 1, b"{}", TARGET).is_err());
    assert!(protocol::extract_bytes(&job, 0, b"{}", TARGET + 300).is_err());
}
