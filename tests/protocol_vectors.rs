//! Current single-query JSON protocol and stake-answer envelope security vectors.
use oracle_node::{
    attested::{self, Answer, Outpoint, ProofEnvelope, StakeAttestation},
    protocol,
};
use serde_json::{Value, json};
fn fixture() -> Value {
    oracle_node::job_builder::make_manifest(&json!({"name":"Exact API field","query_at":1800000000u64,"sources":[{"url":"https://api.example.com/price","profile":"get-json/1","select":{"kind":"pointer","path":"/price"},"as":"json","stamp":null}]}),"1b84c5567b126440995d3ed5aaba0565d71e1834604819ff9c17f5e9d5dd078f",1800000000,&"22".repeat(32)).unwrap()
}
#[test]
fn current_job_roundtrips_and_rejects_old_versions_intervals_and_conversion() {
    let j = fixture();
    let packed = protocol::pack_job(&j).unwrap();
    assert_eq!(protocol::decode_job(&packed).unwrap(), j);
    assert_eq!(j["payment"]["profile"], "orakel-paid-job/2");
    let mut bad = j.clone();
    bad["time"]["step"] = json!(1);
    assert!(protocol::validate(&bad).is_err());
    let mut bad = j.clone();
    bad["output"] = json!({"type":"decimal","scale":6,"unit":"value"});
    assert!(protocol::validate(&bad).is_err());
    let mut bad = j;
    bad["payment"]["profile"] = json!("orakel-paid-job/1");
    assert!(protocol::validate(&bad).is_err());
}
fn envelope() -> ProofEnvelope {
    ProofEnvelope {
        protocol: attested::PROTOCOL,
        answer: Answer {
            network: oracle_node::governance::network_id("kaspa-mainnet"),
            job: [1; 32],
            node: hex::decode("1b84c5567b126440995d3ed5aaba0565d71e1834604819ff9c17f5e9d5dd078f")
                .unwrap()
                .try_into()
                .unwrap(),
            round: 0,
            observed_at: 1800000001,
            values: vec![json!({"source_index":0,"status":"ok","value":"1.2300"})],
        },
        stake: StakeAttestation {
            token: hex::decode(oracle_node::chain::contracts::TOKEN_ID)
                .unwrap()
                .try_into()
                .unwrap(),
            amount_atoms: 1_400_000_000_000,
            origin_daa: 500_000_000,
            gate_birth_daa: 0,
            origin_author: Outpoint {
                txid: [2; 32],
                index: 0,
            },
            gate_input: Outpoint {
                txid: [3; 32],
                index: 0,
            },
            token_input: Outpoint {
                txid: [3; 32],
                index: 1,
            },
            stake_id: [4; 32],
        },
    }
}
#[test]
fn stake_envelope_commits_exact_api_spelling_and_all_identity_fields() {
    let e = envelope();
    let bytes = e.encode().unwrap();
    assert_eq!(ProofEnvelope::decode(&bytes).unwrap(), e);
    for field in 0..8 {
        let mut changed = e.clone();
        match field {
            0 => changed.answer.job[0] ^= 1,
            1 => changed.answer.network[0] ^= 1,
            2 => changed.answer.round = 1,
            3 => changed.stake.amount_atoms += 1,
            4 => changed.stake.origin_daa -= 1,
            5 => changed.stake.origin_author.txid[0] ^= 1,
            6 => changed.stake.stake_id[0] ^= 1,
            _ => changed.answer.values[0]["value"] = json!("1.23"),
        }
        assert_ne!(changed.digest().unwrap(), e.digest().unwrap());
    }
    let mut json = serde_json::to_value(&e).unwrap();
    json["stake"]["verified"] = json!(true);
    let mut forged = bytes[..attested::ANSWER_DOMAIN.len() + 104].to_vec();
    forged.extend(protocol::canonical(&json).unwrap());
    assert!(ProofEnvelope::decode(&forged).is_err());
    let mut prefix = bytes.clone();
    prefix[attested::ANSWER_DOMAIN.len()] ^= 1;
    assert!(ProofEnvelope::decode(&prefix).is_err());
    let mut duplicate = bytes.clone();
    duplicate.pop();
    duplicate.extend_from_slice(b",\"protocol\":4}");
    assert!(ProofEnvelope::decode(&duplicate).is_err());
    let mut old = bytes;
    old[attested::ANSWER_DOMAIN.len() - 2] = b'1';
    assert!(ProofEnvelope::decode(&old).is_err());
}
#[test]
fn stake_envelope_rejects_unconfirmed_foreign_tokens_and_oversized_raw_evidence() {
    let mut e = envelope();
    e.stake.origin_daa = 0;
    assert!(e.encode().is_err());
    let mut e = envelope();
    e.stake.token[0] ^= 1;
    assert!(e.encode().is_err());
    let mut e = envelope();
    e.stake.gate_input.txid[0] ^= 1;
    assert!(e.encode().is_err());
    let mut e = envelope();
    e.answer.values[0]["value"] = json!("x".repeat(attested::MAX_PAYLOAD));
    assert!(e.encode().is_err());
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
        assert!(protocol::validate(&j).is_err(), "{u}");
    }
    let j = fixture();
    let mut p = protocol::pack_job(&j).unwrap();
    p[4] = 1;
    assert!(protocol::decode_job(&p).is_err());
    let mut p = protocol::pack_job(&j).unwrap();
    p.push(0);
    assert!(protocol::decode_job(&p).is_err());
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
        protocol::validate(&j).unwrap();
    }
    let source = j["sources"][0].clone();
    for i in 1..3 {
        let mut next = source.clone();
        next["url"] = json!(format!("https://api.example.com/{i}"));
        j["sources"].as_array_mut().unwrap().push(next);
    }
    j["policy"]["min"] = json!(3);
    protocol::validate(&j).unwrap();
    assert_eq!(
        protocol::decode_job(&protocol::pack_job(&j).unwrap()).unwrap(),
        j
    );
    let mut bad = j.clone();
    bad["output"]["scale"] = json!(0);
    assert!(protocol::validate(&bad).is_err());
    let mut bad = j.clone();
    bad["output"]["unit"] = json!("USD");
    assert!(protocol::validate(&bad).is_err());
    let mut bad = j.clone();
    bad["sources"][0]["mul"] = json!("1");
    assert!(protocol::validate(&bad).is_err());
    let mut bad = j.clone();
    bad["sources"][0]["select"] = json!({"kind":"raw"});
    assert!(protocol::validate(&bad).is_err());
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
