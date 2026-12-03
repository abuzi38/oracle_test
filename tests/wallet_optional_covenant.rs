//! Optional covenant absence is representational; financial identity is immutable.
use anyhow::Result;
use oracle_node::storage::Store;
use serde_json::{Value, json};
use std::path::Path;

const KEY: &str = "1b84c5567b126440995d3ed5aaba0565d71e1834604819ff9c17f5e9d5dd078f";
fn h(n: u64) -> String {
    format!("{n:064x}")
}
fn ordinary(explicit_null: bool) -> Value {
    let mut cell = json!({"outpoint":{"transactionId":h(10),"index":0},"asset":"kas",
        "utxoEntry":{"amount":"100000000","blockDaaScore":"100","isCoinbase":false,
        "scriptPublicKey":{"version":0,"scriptPublicKey":format!("20{KEY}ac")}}});
    if explicit_null {
        cell["utxoEntry"]["covenantId"] = Value::Null;
    }
    cell
}
fn scan(store: &Store, anchor: u64, upserts: &[Value], hints: &[Value]) -> Result<()> {
    store.apply_scan(&json!({"cursor":h(anchor),"scan_anchors":[h(anchor)],
        "wallet_upserts":upserts,"wallet_hints":hints,"local_effect":true}))
}
fn funding_intent(store: &Store) -> Result<Value> {
    let payload = json!({"txid":h(90),"inputs":[{"txid":h(10),"index":0}],
        "immutable_signed_bytes":"synthetic financial evidence"});
    store.save_wallet_transaction(&payload, "submitted")?;
    Ok(payload)
}

#[test]
fn ordinary_hint_replay_accepts_null_and_missing_without_rewriting_stored_cell() -> Result<()> {
    for explicit_null in [false, true] {
        let store = Store::open(Path::new(":memory:"), None)?;
        let original = ordinary(explicit_null);
        scan(&store, 1, std::slice::from_ref(&original), &[])?;
        let mut hint = ordinary(!explicit_null);
        hint["utxoEntry"]["blockDaaScore"] = json!("0");
        scan(&store, 2, &[], &[hint])?;
        assert_eq!(store.get_cursor()?, Some(h(2)));
        assert_eq!(store.wallet_cells()?, vec![original]);
    }
    Ok(())
}

#[test]
fn ordinary_live_refresh_preserves_optional_representation_and_proof_extensions() -> Result<()> {
    for explicit_null in [false, true] {
        let store = Store::open(Path::new(":memory:"), None)?;
        let mut original = ordinary(explicit_null);
        original["proof_extension"] = json!({"commitment":h(31)});
        original["utxoEntry"]["verified_source"] = json!("retained");
        scan(&store, 1, std::slice::from_ref(&original), &[])?;
        let financial = funding_intent(&store)?;
        let mut incoming = ordinary(!explicit_null);
        incoming["utxoEntry"]["blockDaaScore"] = json!("200");
        scan(&store, 2, &[incoming], &[])?;
        original["utxoEntry"]["blockDaaScore"] = json!("200");
        assert_eq!(store.wallet_cells()?, vec![original]);
        assert_eq!(
            store.wallet_transaction(&h(90))?.unwrap()["payload"],
            financial
        );
        assert_eq!(
            store.wallet_transaction(&h(90))?.unwrap()["status"],
            "submitted"
        );
        assert!(store.reserved_inputs()?.contains(&(h(10), 0)));
        assert_eq!(store.get_cursor()?, Some(h(2)));
    }
    Ok(())
}

#[test]
fn spent_ordinary_cell_restores_across_optional_shape_reorg_with_financial_reservation()
-> Result<()> {
    for explicit_null in [false, true] {
        let store = Store::open(Path::new(":memory:"), None)?;
        let original = ordinary(explicit_null);
        scan(&store, 1, std::slice::from_ref(&original), &[])?;
        let payload = funding_intent(&store)?;
        store.apply_scan(&json!({"cursor":h(2),"scan_anchors":[h(2)],
            "accepted_txids":[h(90)],"wallet_spent":[original["outpoint"]]}))?;
        assert!(store.wallet_cells()?.is_empty());
        assert_eq!(
            store.wallet_transaction(&h(90))?.unwrap()["status"],
            "confirmed"
        );
        let snapshot = store.recovery_snapshot()?;
        let mut verified = ordinary(!explicit_null);
        verified["utxoEntry"]["blockDaaScore"] = json!("101");
        store.recover_reorg_verified(
            &h(2),
            &[h(2)],
            &h(1),
            &snapshot,
            std::slice::from_ref(&verified),
            &[h(90)],
        )?;
        assert_eq!(store.get_cursor()?, Some(h(1)));
        assert_eq!(store.wallet_cells()?, vec![verified]);
        let restored = store.wallet_transaction(&h(90))?.unwrap();
        assert_eq!(restored["payload"], payload);
        assert_eq!(restored["status"], "submitted");
        assert!(store.reserved_inputs()?.contains(&(h(10), 0)));
    }
    Ok(())
}

#[test]
fn real_identity_changes_roll_back_hint_and_upsert_batches_including_financials() -> Result<()> {
    for covenant in [false, true] {
        for path in ["hint", "upsert"] {
            for field in [
                "covenant",
                "covenant_substitution",
                "amount",
                "script",
                "coinbase",
                "asset",
                "token_amount",
            ] {
                let store = Store::open(Path::new(":memory:"), None)?;
                let mut original = ordinary(true);
                if covenant {
                    original["utxoEntry"]["covenantId"] = json!(h(33));
                    original["asset"] = json!("soluni504e");
                    original["amount_raw"] = json!("700000000000");
                }
                scan(&store, 1, std::slice::from_ref(&original), &[])?;
                funding_intent(&store)?;
                let before = store.recovery_snapshot()?;
                let mut changed = original;
                match field {
                    "covenant" => {
                        changed["utxoEntry"]["covenantId"] =
                            if covenant { Value::Null } else { json!(h(34)) }
                    }
                    "covenant_substitution" => changed["utxoEntry"]["covenantId"] = json!(h(35)),
                    "amount" => changed["utxoEntry"]["amount"] = json!("100000001"),
                    "script" => {
                        changed["utxoEntry"]["scriptPublicKey"]["scriptPublicKey"] = json!("51")
                    }
                    "coinbase" => changed["utxoEntry"]["isCoinbase"] = json!(true),
                    "asset" => changed["asset"] = json!("different_asset"),
                    "token_amount" => changed["amount_raw"] = json!("700000000001"),
                    _ => unreachable!(),
                }
                let mut unrelated = ordinary(true);
                unrelated["outpoint"]["transactionId"] = json!(h(11));
                let upserts = if path == "upsert" {
                    vec![unrelated, changed.clone()]
                } else {
                    vec![unrelated]
                };
                let hints = if path == "hint" {
                    vec![changed]
                } else {
                    vec![]
                };
                assert!(
                    store
                        .apply_scan(&json!({"cursor":h(2),"scan_anchors":[h(2)],
                    "accepted_txids":[h(90)],"wallet_upserts":upserts,"wallet_hints":hints,
                    "local_effect":true}))
                        .is_err(),
                    "allowed {field} via {path}, covenant={covenant}"
                );
                assert_eq!(store.recovery_snapshot()?, before);
            }
        }
    }
    Ok(())
}

#[test]
fn optional_compatibility_does_not_allow_null_proof_extensions() -> Result<()> {
    for field in ["proof_extension", "entry_extension"] {
        let store = Store::open(Path::new(":memory:"), None)?;
        let original = ordinary(false);
        scan(&store, 1, std::slice::from_ref(&original), &[])?;
        let before = store.recovery_snapshot()?;
        let mut changed = original;
        if field == "entry_extension" {
            changed["utxoEntry"][field] = Value::Null;
        } else {
            changed[field] = Value::Null;
        }
        assert!(scan(&store, 2, &[changed], &[]).is_err());
        assert_eq!(store.recovery_snapshot()?, before);
    }
    Ok(())
}

#[test]
fn verified_reorg_rejects_lost_or_substituted_real_covenant_and_keeps_financial_state() -> Result<()>
{
    for replacement in [None, Some(Value::Null), Some(json!(h(34)))] {
        let store = Store::open(Path::new(":memory:"), None)?;
        let mut original = ordinary(true);
        original["asset"] = json!("soluni504e");
        original["amount_raw"] = json!("700000000000");
        original["utxoEntry"]["covenantId"] = json!(h(33));
        scan(&store, 1, std::slice::from_ref(&original), &[])?;
        funding_intent(&store)?;
        store.apply_scan(&json!({"cursor":h(2),"scan_anchors":[h(2)],
            "accepted_txids":[h(90)],"wallet_spent":[original["outpoint"]]}))?;
        let before = store.recovery_snapshot()?;
        let mut changed = original;
        match replacement {
            None => {
                changed["utxoEntry"]
                    .as_object_mut()
                    .unwrap()
                    .remove("covenantId");
            }
            Some(value) => changed["utxoEntry"]["covenantId"] = value,
        }
        assert!(
            store
                .recover_reorg_verified(&h(2), &[h(2)], &h(1), &before, &[changed], &[h(90)])
                .is_err()
        );
        assert_eq!(store.recovery_snapshot()?, before);
        assert_eq!(store.get_cursor()?, Some(h(2)));
        assert_eq!(
            store.wallet_transaction(&h(90))?.unwrap()["status"],
            "confirmed"
        );
    }
    Ok(())
}
