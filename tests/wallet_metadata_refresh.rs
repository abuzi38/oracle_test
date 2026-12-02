//! Metadata refresh must not change immutable ownership or committed amounts.
use anyhow::Result;
use oracle_node::{
    chain::contracts::{TOKEN_ID, spk, token_program},
    storage::{Store, canonical},
};
use serde_json::{Value, json};
use std::path::Path;

const KEY: &str = "1b84c5567b126440995d3ed5aaba0565d71e1834604819ff9c17f5e9d5dd078f";
fn hash(n: u8) -> String {
    format!("{n:02x}").repeat(32)
}
fn ordinary() -> Value {
    json!({"outpoint":{"transactionId":hash(10),"index":0},"asset":"kas",
        "utxoEntry":{"amount":"100000000","blockDaaScore":"0","isCoinbase":false,
        "scriptPublicKey":{"version":0,"scriptPublicKey":format!("20{KEY}ac")}}})
}
fn token() -> Result<Value> {
    let mut cell = ordinary();
    cell["asset"] = json!("soluni504e");
    cell["amount_raw"] = json!("1400000000000");
    cell["utxoEntry"]["covenantId"] = json!(TOKEN_ID);
    cell["utxoEntry"]["scriptPublicKey"]["scriptPublicKey"] = json!(hex::encode(spk(
        &token_program(1400000000000, &hex::decode(KEY)?, 0)?
    )));
    Ok(cell)
}
fn attested_proof() -> Result<Value> {
    // Public storage metadata fixture; it is deliberately not spendable funding.
    let digest = [0x42; 32];
    let redeem = vec![0x42; 32];
    let mut cell = ordinary();
    cell["utxoEntry"]["covenantId"] = json!(hash(20));
    cell["utxoEntry"]["scriptPublicKey"]["scriptPublicKey"] = json!(hex::encode(spk(&redeem)));
    cell["attestation_digest"] = json!(hex::encode(digest));
    cell["attestation_program_hex"] = json!(hex::encode(redeem));
    Ok(cell)
}
fn store(limits: Option<Value>) -> Result<Store> {
    Store::open(Path::new(":memory:"), limits)
}
fn scan(store: &Store, anchor: u8, cells: &[Value]) -> Result<()> {
    store.apply_scan(&json!({"cursor":hash(anchor),"scan_anchors":[hash(anchor)],
        "wallet_upserts":cells,"wallet_hints":cells,"local_effect":true}))
}
fn refresh_twice(mut cell: Value) -> Result<()> {
    let store = store(None)?;
    scan(&store, 1, std::slice::from_ref(&cell))?;
    for (anchor, daa) in [(2, "123456"), (3, "123999")] {
        cell["utxoEntry"]["blockDaaScore"] = json!(daa);
        scan(&store, anchor, std::slice::from_ref(&cell))?;
        assert_eq!(store.get_cursor()?, Some(hash(anchor)));
        assert_eq!(store.wallet_cells()?, vec![cell.clone()]);
        assert!(store.wallet_transactions(None)?.is_empty());
    }
    Ok(())
}
#[test]
fn ordinary_outpoint_refreshes_daa_without_stalling_scan() -> Result<()> {
    refresh_twice(ordinary())
}
#[test]
fn token_outpoint_refreshes_daa_without_changing_token_identity() -> Result<()> {
    refresh_twice(token()?)
}
#[test]
fn proof_outpoint_refreshes_daa_without_changing_preimage_or_program() -> Result<()> {
    refresh_twice(attested_proof()?)
}
#[test]
fn every_immutable_change_rejects_the_whole_scan() -> Result<()> {
    let base = attested_proof()?;
    let cases = [
        ("/asset", json!("soluni504e")),
        ("/amount_raw", json!("1400000000000")),
        ("/utxoEntry/amount", json!("99999999")),
        (
            "/utxoEntry/scriptPublicKey",
            ordinary()["utxoEntry"]["scriptPublicKey"].clone(),
        ),
        ("/utxoEntry/covenantId", json!(hash(21))),
        ("/utxoEntry/isCoinbase", json!(true)),
        ("/attestation_program_hex", json!("51")),
        ("/attestation_digest", json!(hash(22))),
    ];
    for (path, replacement) in cases {
        let store = store(None)?;
        scan(&store, 1, std::slice::from_ref(&base))?;
        let before = store.recovery_snapshot()?;
        let mut changed = base.clone();
        if path == "/amount_raw" {
            changed["amount_raw"] = replacement;
        } else {
            *changed.pointer_mut(path).expect("fixture field exists") = replacement;
        }
        changed["utxoEntry"]["blockDaaScore"] = json!("123456");
        // Insert another valid outpoint first: failure must roll that back too.
        let mut unrelated = ordinary();
        unrelated["outpoint"]["transactionId"] = json!(hash(5));
        assert!(
            store.apply_scan(&json!({"cursor":hash(2),"scan_anchors":[hash(2)],"wallet_upserts":[unrelated,changed],"local_effect":true})).is_err(),
            "allowed change at {path}"
        );
        assert_eq!(
            store.recovery_snapshot()?,
            before,
            "partial commit at {path}"
        );
    }
    let store = store(None)?;
    let original = token()?;
    scan(&store, 1, std::slice::from_ref(&original))?;
    let before = store.recovery_snapshot()?;
    let mut changed = original;
    changed["amount_raw"] = json!("1400000000001");
    assert!(store.apply_scan(&json!({"cursor":hash(2),"scan_anchors":[hash(2)],"wallet_upserts":[changed],"local_effect":true})).is_err());
    assert_eq!(store.recovery_snapshot()?, before);
    Ok(())
}
#[test]
fn metadata_byte_growth_obeys_shared_budget_and_rolls_back() -> Result<()> {
    let cell = ordinary();
    let mut updated = cell.clone();
    updated["utxoEntry"]["blockDaaScore"] = json!("123456789012345");
    let required = canonical(&updated)?.len();
    let store = store(Some(json!({"max_wallet_bytes":required-1})))?;
    scan(&store, 1, &[cell])?;
    let before = store.recovery_snapshot()?;
    let error = scan(&store, 2, &[updated]).unwrap_err();
    assert!(format!("{error:#}").contains("wallet byte limit reached"));
    assert_eq!(store.recovery_snapshot()?, before);
    Ok(())
}
#[test]
fn shrinking_metadata_frees_bytes_for_a_new_outpoint() -> Result<()> {
    let mut first = ordinary();
    first["utxoEntry"]["blockDaaScore"] = json!("123456789012345");
    let mut refreshed = first.clone();
    refreshed["utxoEntry"]["blockDaaScore"] = json!("1");
    let mut second = ordinary();
    second["outpoint"]["transactionId"] = json!(hash(11));
    let budget = canonical(&refreshed)?.len() + canonical(&second)?.len();
    let store = store(Some(
        json!({"max_wallet_bytes":budget,"max_wallet_cells":2}),
    ))?;
    scan(&store, 1, &[first])?;
    scan(&store, 2, &[refreshed.clone(), second.clone()])?;
    assert_eq!(store.get_cursor()?, Some(hash(2)));
    assert_eq!(store.wallet_cells()?, vec![refreshed, second]);
    Ok(())
}

#[test]
fn absent_proof_fields_cannot_become_explicit_null() -> Result<()> {
    for field in ["attestation_digest", "attestation_program_hex"] {
        let store = store(None)?;
        let original = ordinary();
        scan(&store, 1, std::slice::from_ref(&original))?;
        let before = store.recovery_snapshot()?;
        let mut incoming = original;
        incoming[field] = Value::Null;
        incoming["utxoEntry"]["blockDaaScore"] = json!("123456");
        assert!(
            store
                .apply_scan(&json!({"cursor":hash(2),"scan_anchors":[hash(2)],
            "wallet_upserts":[incoming],"local_effect":true}))
                .is_err(),
            "allowed null proof presence at {field}"
        );
        assert_eq!(store.recovery_snapshot()?, before);
    }
    Ok(())
}
#[test]
fn incoming_missing_proof_preserves_existing_proof_metadata() -> Result<()> {
    let original = attested_proof()?;
    for field in ["attestation_digest", "attestation_program_hex"] {
        let store = store(None)?;
        scan(&store, 1, std::slice::from_ref(&original))?;
        let mut incoming = original.clone();
        incoming.as_object_mut().unwrap().remove(field);
        incoming["utxoEntry"]["blockDaaScore"] = json!("123456");
        scan(&store, 2, &[incoming])?;
        assert_eq!(store.wallet_cells()?[0][field], original[field]);
        assert_eq!(store.get_cursor()?, Some(hash(2)));
    }
    Ok(())
}

#[test]
fn refresh_preserves_existing_extensions_and_rejects_conflicting_replacements() -> Result<()> {
    let mut original = ordinary();
    original["future_proof_extension"] = json!({"version":1,"commitment":hash(45)});
    original["utxoEntry"]["source_extension"] = json!("verified");
    let store = store(None)?;
    scan(&store, 1, std::slice::from_ref(&original))?;
    let mut incoming = ordinary();
    incoming["utxoEntry"]["blockDaaScore"] = json!("123456");
    incoming["observation_tag"] = json!("accepted");
    scan(&store, 2, std::slice::from_ref(&incoming))?;
    let retained = &store.wallet_cells()?[0];
    assert_eq!(
        retained["future_proof_extension"],
        original["future_proof_extension"]
    );
    assert_eq!(retained["utxoEntry"]["source_extension"], "verified");
    assert_eq!(retained["observation_tag"], "accepted");
    assert_eq!(retained["utxoEntry"]["blockDaaScore"], "123456");
    let before = store.recovery_snapshot()?;
    incoming["future_proof_extension"] = json!({"version":1,"commitment":hash(46)});
    assert!(
        store
            .apply_scan(&json!({"cursor":hash(3),"scan_anchors":[hash(3)],
        "wallet_upserts":[incoming],"local_effect":true}))
            .is_err()
    );
    assert_eq!(store.recovery_snapshot()?, before);
    Ok(())
}

#[test]
fn omitted_extensions_with_unchanged_metadata_are_a_true_journal_noop() -> Result<()> {
    let mut original = ordinary();
    original["future_proof_extension"] = json!({"version":1,"commitment":hash(45)});
    original["utxoEntry"]["source_extension"] = json!("verified");
    let store = store(None)?;
    scan(&store, 1, std::slice::from_ref(&original))?;
    let before = store.recovery_snapshot()?;
    // Omission preserves old extensions and therefore changes no bytes. An
    // unnecessary UPDATE would still advance reorg_epoch through SQL triggers.
    assert_eq!(store.import_wallet_cells(&[ordinary()])?, 0);
    assert_eq!(store.recovery_snapshot()?, before);
    assert_eq!(store.wallet_cells()?, vec![original]);
    Ok(())
}

#[test]
fn generic_proof_extension_presence_and_nested_metadata_remain_immutable() -> Result<()> {
    for path in [
        "/attestation_digest",
        "/utxoEntry/proof_extension",
        "/amount_raw",
        "/utxoEntry/covenantId",
    ] {
        let store = store(None)?;
        let original = ordinary();
        scan(&store, 1, std::slice::from_ref(&original))?;
        let before = store.recovery_snapshot()?;
        let mut incoming = original.clone();
        if let Some(key) = path.strip_prefix("/utxoEntry/") {
            incoming["utxoEntry"][key] = Value::Null;
        } else {
            incoming[&path[1..]] = Value::Null;
        }
        assert!(
            scan(&store, 2, &[incoming]).is_err(),
            "null presence at {path}"
        );
        assert_eq!(store.recovery_snapshot()?, before);
    }
    let store = store(None)?;
    let mut original = ordinary();
    original["proof_extension"] = Value::Null;
    scan(&store, 1, std::slice::from_ref(&original))?;
    let mut incoming = original.clone();
    incoming["proof_extension"] = json!("changed");
    let before = store.recovery_snapshot()?;
    assert!(scan(&store, 2, &[incoming]).is_err());
    assert_eq!(store.recovery_snapshot()?, before);
    // Omitting an existing explicit null preserves the original metadata.
    scan(&store, 2, &[ordinary()])?;
    assert!(
        store.wallet_cells()?[0]
            .get("proof_extension")
            .is_some_and(Value::is_null)
    );
    Ok(())
}
