use super::*;
const OWNER: &str = "1111111111111111111111111111111111111111111111111111111111111111";
const NOW: u64 = 1_800_000_000_000;
fn primary_fixture() -> Value {
    json!({
    "meta":{
    "network":"mainnet",
    "generation":"1",
    "source_run":"fixture",
    "source_fingerprint":"22".repeat(32),
    "decoder_fingerprint":"33".repeat(32),
    "stale":false,
    "source_caught_up":true,
    "snapshot_at":chrono::DateTime::from_timestamp_millis(NOW as i64).unwrap().to_rfc3339(),
    "source_updated_at":chrono::DateTime::from_timestamp_millis(NOW as i64).unwrap().to_rfc3339()
    },
    "data":{
    "available":true,
    "covenant_id":TOKEN_ID,
    "owner_scheme":0,
    "owner_value":OWNER,
    "basis":"indexed_unspent_outputs",
    "balance_raw":"12300",
    "output_count":"1",
    "outputs":[
    {
    "covenant_id":TOKEN_ID,
    "owner_scheme":0,
    "owner_value":OWNER,
    "basis":"indexed_unspent_outputs",
    "balance_raw":"12300",
    "txid":"44".repeat(32),
    "output_index":2
    }
    ]
    }
    })
}
fn kascov_fixture() -> (Value, Value, Value) {
    let (program, public) = script(OWNER, 12300, 0).unwrap();
    let row = json!({
    "amount_str":"12300",
    "owner_scheme":"00",
    "owner":format!("00{OWNER}"),
    "class":ZERO,
    "extension_commitment":ZERO,
    "borrow_scheme":"00",
    "borrow_guard":ZERO,
    "is_minter":false,
    "program_hex":hex::encode(program),
    "script_hex":public,
    "outpoint":format!("{}:2",
    "44".repeat(32)),
    "value_sompi":100000000
    });
    (
        json!({
        "network":"mainnet",
        "generated_at_ms":NOW,
        "tip_at_ms":NOW,
        "tip_daa":1000,
        "token":{
        "covenant_id":TOKEN_ID,
        "claimed_decimals":8,
        "claimed_name":"Soluni504E",
        "status":"verified",
        "standard":{
        "template_hash":TEMPLATE,
        "conformant":true
        },
        "unresolved_cells":0
        },
        "validation":{
        "status":"verified",
        "unresolved_cells":0
        },
        "balances":[
        {
        "owner_scheme":"00",
        "owner":OWNER,
        "class":ZERO,
        "cells":1,
        "balance_str":"12300"
        }
        ]
        }),
        json!({"network":"mainnet","generated_at_ms":NOW,"token_id":TOKEN_ID,"cells":[row],"omitted_over_limit":0,"omitted_unproven":0,"omitted_unvalued":0}),
        json!({"networkName":"kaspa-mainnet","virtualDaaScore":"1001"}),
    )
}
#[test]
fn kasvio_snapshot_requires_exact_owner_total_and_unknown_carrier_stays_null() -> Result<()> {
    let doc = primary_fixture();
    let result = primary(&doc, OWNER, NOW)?;
    assert_eq!(result.total, 12300);
    assert_eq!(result.cells.len(), 1);
    assert!(result.cells[0]["utxoEntry"]["amount"].is_null());
    assert_eq!(result.cells[0]["asset"], "soluni504e");
    assert_eq!(result.cells[0]["utxoEntry"]["covenantId"], TOKEN_ID);
    for (field, value) in [
        ("balance_raw", json!("12301")),
        ("owner_scheme", json!("0")),
        ("available", json!(false)),
    ] {
        let mut changed = doc.clone();
        changed["data"][field] = value;
        assert!(primary(&changed, OWNER, NOW).is_err());
    }
    Ok(())
}
#[test]
fn kasvio_zero_is_valid_but_stale_incomplete_duplicate_and_noncanonical_are_not() -> Result<()> {
    let doc = primary_fixture();
    let mut zero = doc.clone();
    zero["data"]["balance_raw"] = json!("0");
    zero["data"]["output_count"] = json!("0");
    zero["data"]["outputs"] = json!([]);
    assert_eq!(primary(&zero, OWNER, NOW)?.total, 0);
    for field in ["stale", "source_caught_up"] {
        let mut changed = doc.clone();
        changed["meta"][field] = json!(field == "stale");
        assert!(primary(&changed, OWNER, NOW).is_err());
    }
    let mut changed = doc.clone();
    changed["data"]["outputs"] = json!([doc["data"]["outputs"][0], doc["data"]["outputs"][0]]);
    changed["data"]["output_count"] = json!("2");
    changed["data"]["balance_raw"] = json!("24600");
    assert!(primary(&changed, OWNER, NOW).is_err());
    for value in [
        json!(12300),
        json!("012300"),
        json!("9223372036854775808"),
        json!("-1"),
    ] {
        let mut changed = doc.clone();
        changed["data"]["outputs"][0]["balance_raw"] = value;
        assert!(primary(&changed, OWNER, NOW).is_err());
    }
    assert!(protocol::loads(br#"{"meta":{},"meta":{}}"#).is_err());
    Ok(())
}
#[test]
fn kascov_requires_complete_grouped_snapshot_and_locally_reconstructed_program() -> Result<()> {
    let (summary, doc, dag) = kascov_fixture();
    let result = fallback(&summary, &doc, OWNER, &dag, NOW)?;
    assert_eq!(result.total, 12300);
    assert_eq!(result.cells[0]["utxoEntry"]["amount"], "100000000");
    for field in ["omitted_over_limit", "omitted_unproven", "omitted_unvalued"] {
        let mut changed = doc.clone();
        changed[field] = json!(1);
        assert!(fallback(&summary, &changed, OWNER, &dag, NOW).is_err());
    }
    let mut changed = summary.clone();
    changed["balances"][0]["cells"] = json!(2);
    assert!(fallback(&changed, &doc, OWNER, &dag, NOW).is_err());
    let mut changed = doc.clone();
    changed["cells"][0]["program_hex"] = json!("00".repeat(4031));
    assert!(fallback(&summary, &changed, OWNER, &dag, NOW).is_err());
    let mut changed = summary.clone();
    changed["balances"] = json!([]);
    assert!(fallback(&changed, &doc, OWNER, &dag, NOW).is_err());
    Ok(())
}
#[test]
fn kascov_fresh_complete_absence_is_zero_and_lag_unresolved_duplicates_fail() -> Result<()> {
    let (summary, doc, dag) = kascov_fixture();
    let result = fallback(&summary, &doc, &"55".repeat(32), &dag, NOW)?;
    assert_eq!(result.total, 0);
    assert!(result.cells.is_empty());
    for field in ["generated_at_ms", "tip_at_ms"] {
        let mut changed = summary.clone();
        changed[field] = json!(NOW - 120001);
        assert!(fallback(&changed, &doc, OWNER, &dag, NOW).is_err());
    }
    let mut changed = summary.clone();
    changed["tip_daa"] = json!(0);
    let mut high = dag.clone();
    high["virtualDaaScore"] = json!("1201");
    assert!(fallback(&changed, &doc, OWNER, &high, NOW).is_err());
    let mut changed = summary.clone();
    changed["validation"]["unresolved_cells"] = json!(1);
    assert!(fallback(&changed, &doc, OWNER, &dag, NOW).is_err());
    let mut changed = doc.clone();
    changed["cells"] = json!([doc["cells"][0], doc["cells"][0]]);
    assert!(fallback(&summary, &changed, OWNER, &dag, NOW).is_err());
    Ok(())
}
#[test]
fn kasvio_replayed_timestamps_and_invalid_metadata_are_rejected() -> Result<()> {
    let document = primary_fixture();
    for field in ["snapshot_at", "source_updated_at"] {
        for timestamp in [NOW - 120001, NOW + 5001] {
            let mut changed = document.clone();
            changed["meta"][field] = json!(
                chrono::DateTime::from_timestamp_millis(timestamp as i64)
                    .unwrap()
                    .to_rfc3339()
            );
            assert!(primary(&changed, OWNER, NOW).is_err());
        }
        let mut changed = document.clone();
        changed["meta"].as_object_mut().unwrap().remove(field);
        assert!(primary(&changed, OWNER, NOW).is_err());
    }
    for field in ["source_fingerprint", "decoder_fingerprint"] {
        let mut changed = document.clone();
        changed["meta"][field] = json!("bad");
        assert!(primary(&changed, OWNER, NOW).is_err());
    }
    Ok(())
}
#[test]
fn kascov_accepts_more_than_sixty_four_owned_cells_with_exact_totals() -> Result<()> {
    let (mut summary, mut document, dag) = kascov_fixture();
    let cell = document["cells"][0].clone();
    document["cells"] = json!(
        (0..65)
            .map(|index| {
                let mut row = cell.clone();
                row["outpoint"] = json!(format!("{}:{index}", "44".repeat(32)));
                row
            })
            .collect::<Vec<_>>()
    );
    summary["balances"][0]["cells"] = json!(65);
    summary["balances"][0]["balance_str"] = json!((65u128 * 12300).to_string());
    assert!(serde_json::to_vec(&document)?.len() < MAX_BYTES);
    let snapshot = fallback(&summary, &document, OWNER, &dag, NOW)?;
    assert_eq!(snapshot.cells.len(), 65);
    assert_eq!(snapshot.total, 65 * 12300);
    Ok(())
}
#[test]
fn kascov_untrusted_unicode_owner_and_control_variants_fail_without_panics() -> Result<()> {
    let (summary, document, dag) = kascov_fixture();
    let mut unicode = document.clone();
    unicode["cells"][0]["owner"] = json!(format!("€{}", "a".repeat(63)));
    assert!(fallback(&summary, &unicode, OWNER, &dag, NOW).is_err());
    for (field, value) in [
        ("borrow_scheme", json!("01")),
        ("borrow_guard", json!("ff".repeat(32))),
        ("extension_commitment", json!("ff".repeat(32))),
        ("is_minter", json!(true)),
        ("owner_scheme", json!("05")),
        ("value_sompi", json!("100000000")),
    ] {
        let mut changed = document.clone();
        changed["cells"][0][field] = value;
        assert!(fallback(&summary, &changed, OWNER, &dag, NOW).is_err());
    }
    let mut changed = document.clone();
    changed["cells"][0]["outpoint"] = json!(format!("{}:02", "44".repeat(32)));
    assert!(fallback(&summary, &changed, OWNER, &dag, NOW).is_err());
    Ok(())
}
