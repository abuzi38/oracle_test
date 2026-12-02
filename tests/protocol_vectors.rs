//! Current HTTP extraction and strict JSON boundary vectors.
use oracle_node::protocol;
use serde_json::{Value, json};
fn fixture() -> Value {
    oracle_node::job_builder::make_manifest(&json!({"name":"Exact API field","query_at":1800000000u64,"sources":[{"url":"https://api.example.com/price","profile":"get-json/1","select":{"kind":"pointer","path":"/price"},"as":"json","stamp":null}]}),"1b84c5567b126440995d3ed5aaba0565d71e1834604819ff9c17f5e9d5dd078f",1800000000,&"22".repeat(32)).unwrap()
}
#[test]
fn transport_is_never_an_onchain_job() {
    let j = fixture();
    assert_eq!(j["profile"], "oracle-http-collection/1");
    assert!(j.get("payment").is_none());
    assert!(protocol::validate(&j).is_err());
    assert!(protocol::pack_job(&j).is_err());
    assert!(protocol::decode_job(b"OJOB\x04").is_err());
}
#[test]
fn canonical_utf16_and_strict_json() {
    assert_eq!(
        String::from_utf8(protocol::canonical(&json!({"\u{e000}":1,"\u{10000}":2})).unwrap())
            .unwrap(),
        "{\"\u{10000}\":2,\"\u{e000}\":1}"
    );
    assert!(protocol::loads(br#"{"x":1,"x":2}"#).is_err());
    assert!(protocol::loads(br#"{"a":[{"x":1,"x":2}]}"#).is_err());
    assert!(protocol::canonical(&json!(1.5)).is_err());
    assert!(protocol::canonical(&json!(9007199254740992u64)).is_err());
}
#[test]
fn reject_unsafe_sources_and_envelopes() {
    let mut j = fixture();
    for u in [
        "http://example.com",
        "https://127.0.0.1",
        "https://[::ffff:127.0.0.1]",
        "https://example.com?token=secret",
        "https://metadata.google.internal",
    ] {
        j["sources"][0]["url"] = json!(u);
        assert!(protocol::source_validate(&j["sources"][0]).is_err(), "{u}");
    }
}
#[test]
fn json_value_preserves_exact_http_tokens_and_pointer_types() {
    let mut j = fixture();
    j["sources"][0]["select"]["path"] = json!("/a~1b/~0key/0");
    for token in [
        "42",
        "1.2300",
        "0.001",
        "1.123456789012345678901234567890",
        "1e-8",
        "1E+1000",
        "1e9999999999999999999",
        "1E+08",
        "-0",
        "1234567890123456789012345678901234567890",
        r#""1.2300""#,
        r#""ab\u0063""#,
        "true",
        "false",
        "null",
        r#"{ "x": [1.2300, true] }"#,
    ] {
        let body = format!("{{\"a/b\":{{\"~key\":[{token}]}}}}");
        let observed = protocol::extract_bytes(&j, 0, body.as_bytes(), 1800000000).unwrap();
        assert_eq!(observed["value"], token);
        assert!(protocol::canonical(&observed).is_ok());
    }
    let long_integer = "7".repeat(5000);
    let body = format!("{{\"a/b\":{{\"~key\":[{long_integer}]}}}}");
    j["sources"][0]["limit"] = json!(32768);
    assert_eq!(
        protocol::extract_bytes(&j, 0, body.as_bytes(), 1800000000).unwrap()["value"],
        long_integer
    );
    j["sources"][0]["select"]["path"] = json!("");
    let nested = format!("{}0{}", "[".repeat(127), "]".repeat(127));
    assert!(protocol::extract_bytes(&j, 0, nested.as_bytes(), 1800000000).is_ok());
    let nested = format!("[{nested}]");
    assert!(protocol::extract_bytes(&j, 0, nested.as_bytes(), 1800000000).is_err());
    let nested_empty = format!("{}{}", "[".repeat(128), "]".repeat(128));
    assert!(protocol::extract_bytes(&j, 0, nested_empty.as_bytes(), 1800000000).is_err());
    assert_eq!(
        protocol::extract_bytes(&j, 0, b" \n1.2300\t", 1800000000).unwrap()["value"],
        "1.2300"
    );
}

#[test]
fn single_json_query_is_bounded_and_supports_three_sources() {
    let mut j = fixture();
    for profile in ["get-json/1", "post-json/1"] {
        j["sources"][0]["profile"] = json!(profile);
        if profile.starts_with("post") {
            j["sources"][0]["body"] = json!("{}");
        }
        protocol::source_validate(&j["sources"][0]).unwrap();
    }
    let source = j["sources"][0].clone();
    for i in 1..3 {
        let mut next = source.clone();
        next["url"] = json!(format!("https://api.example.com/{i}"));
        j["sources"].as_array_mut().unwrap().push(next);
    }
    j["policy"]["min"] = json!(3);
    for source in j["sources"].as_array().unwrap() {
        protocol::source_validate(source).unwrap();
    }
    let mut bad = j.clone();
    bad["output"]["scale"] = json!(0);
    assert!(protocol::extract_bytes(&bad, 0, br#"{"price":1}"#, 1800000000).is_err());
    let mut bad = j.clone();
    bad["output"]["unit"] = json!("USD");
    assert!(protocol::extract_bytes(&bad, 0, br#"{"price":1}"#, 1800000000).is_err());
    let mut bad = j.clone();
    bad["sources"][0]["mul"] = json!("1");
    assert!(protocol::extract_bytes(&bad, 0, br#"{"price":1}"#, 1800000000).is_err());
    let mut bad = j.clone();
    bad["sources"][0]["select"] = json!({"kind":"raw"});
    assert!(protocol::extract_bytes(&bad, 0, br#"{"price":1}"#, 1800000000).is_err());
    j["sources"][0]["limit"] = json!(32768);
    let boundary_token = format!("\"{}\"", "a".repeat(16382));
    let boundary_body = format!("{{\"price\":{boundary_token}}}");
    assert_eq!(
        protocol::extract_bytes(&j, 0, boundary_body.as_bytes(), 1800000000).unwrap()["value"],
        boundary_token
    );
    for body in [
        r#"{"price":1,"price":2}"#.to_string(),
        r#"{"price":1} null"#.to_string(),
        format!("{{\"price\":\"{}\"}}", "a".repeat(16383)),
    ] {
        j["sources"][0]["limit"] = json!(32768);
        assert!(protocol::extract_bytes(&j, 0, body.as_bytes(), 1800000000).is_err());
    }
}
