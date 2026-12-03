use super::*;
fn ready(store: &Store, head: &str, anchor: &str) -> Result<()> {
    store.apply_fifty_updates(&[json!({
    "job_id":"11".repeat(32),
    "anchor":anchor,
    "status":"ready",
    "record":{
    "job":{
    "outpoint":{
    "transactionId":head,
    "index":0
    }
    }
    }
    })])
}
#[test]
fn frozen_choice_and_reorg() -> Result<()> {
    let s = Store::open(Path::new(":memory:"), None)?;
    let id = "11".repeat(32);
    let key = "22".repeat(32);
    let first = "33".repeat(32);
    let second = "44".repeat(32);
    ready(&s, &first, &first)?;
    let original = json!({"selected_source_index":0,"selected_value":"42"});
    assert_eq!(s.save_fifty_observation(&id, &key, &original)?, original);
    assert_eq!(
        s.save_fifty_observation(&id, &key, &json!({"selected_source_index":1}))?,
        original
    );
    ready(&s, &second, &second)?;
    s.rewind_fifty(&[second])?;
    assert_eq!(
        s.fifty_job(&id)?.unwrap()["record"]["job"]["outpoint"]["transactionId"],
        first
    );
    s.rewind_fifty(&[first])?;
    assert_eq!(s.fifty_job(&id)?.unwrap()["status"], "unknown");
    assert_eq!(s.fifty_observation(&id, &key)?, Some(original));
    Ok(())
}
#[test]
fn accepted_competitor_releases_only_until_its_reorg() -> Result<()> {
    let s = Store::open(Path::new(":memory:"), None)?;
    let id = "11".repeat(32);
    let node = "22".repeat(32);
    let head = "33".repeat(32);
    ready(&s, &head, &head)?;
    s.save_fifty_observation(&id, &node, &json!({"selected_value":"42"}))?;
    let point = json!({"transactionId":head,"index":0});
    let signed = json!({"txid":"44".repeat(32),"inputs":[point]});
    s.prepare_fifty_admission(&id, &node, &point, &signed)?;
    assert_eq!(s.reserved_inputs()?.len(), 1);
    // Missing RPC or mempool evidence never calls this accepted-only path.
    let competitor = json!({"txid":"55".repeat(32),"accepting_block":"66".repeat(32),"transaction":{"inputs":[{"previousOutpoint":point}]}});
    s.apply_fifty_cells(&[competitor])?;
    assert_eq!(s.fifty_transactions()?[0]["status"], "expired");
    assert!(s.reserved_inputs()?.is_empty());
    s.rewind_fifty(&["66".repeat(32)])?;
    assert_eq!(s.fifty_transactions()?[0]["status"], "submitted");
    assert_eq!(s.reserved_inputs()?.len(), 1);
    assert_eq!(
        s.fifty_observation(&id, &node)?.unwrap()["selected_value"],
        "42"
    );
    Ok(())
}
#[test]
fn head_compare_and_shared_reservation() -> Result<()> {
    let s = Store::open(Path::new(":memory:"), None)?;
    let id = "11".repeat(32);
    let node = "22".repeat(32);
    let head = "33".repeat(32);
    ready(&s, &head, &head)?;
    s.save_fifty_observation(&id, &node, &json!({"selected_value":"42"}))?;
    let point = json!({"transactionId":head,"index":0});
    let payload = json!({"txid":"44".repeat(32),"inputs":[point]});
    assert!(s.prepare_fifty_admission(&id, &node, &point, &payload)?);
    assert!(!s.prepare_fifty_admission(&id, &node, &point, &payload)?);
    assert!(
        s.save_wallet_transaction(
            &json!({"txid":"55".repeat(32),"inputs":[point]}),
            "prepared"
        )
        .is_err()
    );
    assert!(
        s.prepare_fifty_admission(
            &id,
            &node,
            &json!({"transactionId":"66".repeat(32),"index":0}),
            &payload
        )
        .is_err()
    );
    Ok(())
}
