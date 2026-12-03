//! Idle scheduling must never hide durable financial work or mutate chain state.
use super::*;

fn h(n: u64) -> String {
    format!("{n:064x}")
}
fn head(store: &Store, status: &str, query: Value) -> Result<()> {
    store.db.execute(
        "INSERT INTO fifty_heads VALUES(?,?,?,?)",
        params![
            h(1),
            serde_json::to_string(&json!({"manifest":{
            "profile":crate::fifty_manifest::PROFILE_V2,"query_at":query}}))?,
            status,
            h(10)
        ],
    )?;
    Ok(())
}

#[test]
fn executor_work_gate_covers_financial_intents_without_decoding_payloads() -> Result<()> {
    for (status, fifty, expected) in [
        ("prepared", false, false),
        ("submitted", false, true),
        ("confirmed", false, false),
        ("expired", false, false),
        ("prepared", true, true),
        ("submitted", true, true),
        ("confirmed", true, false),
        ("expired", true, false),
    ] {
        let s = Store::open(Path::new(":memory:"), None)?;
        assert!(!s.has_executor_work(100)?);
        s.db.execute(
            "INSERT INTO wallet_transactions VALUES(?,'invalid payload',?)",
            params![h(20), status],
        )?;
        if fifty {
            s.db.execute(
                "INSERT INTO fifty_receipts VALUES(?,?,?)",
                params![h(1), h(2), h(20)],
            )?;
        }
        assert_eq!(
            s.has_executor_work(100)?,
            expected,
            "{status}, Fifty={fifty}"
        );
    }
    Ok(())
}

#[test]
fn executor_gate_preserves_due_boundaries_and_ignores_invalid_schedules() -> Result<()> {
    for query in [
        json!(101),
        json!(-1),
        json!(100.5),
        json!("100"),
        Value::Null,
    ] {
        let s = Store::open(Path::new(":memory:"), None)?;
        head(&s, "ready", query)?;
        assert!(!s.has_executor_work(100)?);
    }
    let s = Store::open(Path::new(":memory:"), None)?;
    head(&s, "ready", json!(100))?;
    assert!(!s.has_executor_work(99)?);
    assert!(s.has_executor_work(100)?);
    assert_eq!(s.fifty_job_count()?, 1);
    s.db.execute(
        "INSERT INTO fifty_job_rejections VALUES(?,?,?)",
        params![h(1), h(2), "no_valid_numeric_sources"],
    )?;
    assert!(!s.has_executor_work(100)?);
    // The count intentionally preserves the existing hot-head count semantics.
    assert_eq!(s.fifty_job_count()?, 1);
    Ok(())
}

#[test]
fn observation_hint_wakes_only_nonclosed_nonrejected_heads() -> Result<()> {
    for (status, expected) in [("ready", true), ("unknown", true), ("closed", false)] {
        let s = Store::open(Path::new(":memory:"), None)?;
        s.db.execute(
            "INSERT INTO fifty_observations VALUES(?,?,'{}')",
            params![h(1), h(2)],
        )?;
        assert!(!s.has_executor_work(100)?, "orphan observation");
        head(&s, status, json!(101))?;
        assert_eq!(s.has_executor_work(100)?, expected);
        s.db.execute(
            "INSERT INTO fifty_job_rejections VALUES(?,?,?)",
            params![h(1), h(2), "no_valid_numeric_sources"],
        )?;
        assert!(!s.has_executor_work(100)?);
    }
    Ok(())
}

#[test]
fn empty_ingestion_still_checks_history_poison_and_local_effects() -> Result<()> {
    let s = Store::open(Path::new(":memory:"), None)?;
    s.apply_scan(&json!({"cursor":h(10),"scan_anchors":[],"scan_anchor_details":[]}))?;
    assert_eq!(
        s.recovery_snapshot()?["history"].as_array().unwrap().len(),
        1
    );
    let before = s.recovery_snapshot()?;
    s.apply_scan(&json!({"cursor":h(10),"scan_anchors":[],"scan_anchor_details":[]}))?;
    assert_eq!(s.recovery_snapshot()?, before);
    s.apply_scan(&json!({"cursor":h(10),"scan_anchors":[],"local_effect":true}))?;
    assert!(s.reorg_epoch()? > before["epoch"].as_i64().unwrap());
    s.set_cursor(&h(11))?;
    assert!(
        s.apply_scan(&json!({"cursor":h(11),"scan_anchors":[]}))
            .is_err()
    );
    s.poisoned.set(true);
    assert!(
        s.apply_scan(&json!({"cursor":h(11),"scan_anchors":[]}))
            .is_err()
    );
    Ok(())
}

#[test]
fn empty_wallet_delta_does_not_decode_unrelated_hints_or_contact_rpc() -> Result<()> {
    struct NoRpc;
    impl crate::chain::rpc::Rpc for NoRpc {
        fn call(&self, _: &str, _: &Value) -> Result<Value> {
            bail!("empty wallet delta must not contact RPC")
        }
    }
    let s = Store::open(Path::new(":memory:"), None)?;
    s.db.execute(
        "INSERT INTO wallet_cells VALUES(?,0,'invalid old hint')",
        [h(1)],
    )?;
    let chain = crate::chain::Chain::new(std::sync::Arc::new(NoRpc), Path::new("unused"));
    let mut wallet = crate::wallet::state::WalletState {
        identity: json!({"network":"kaspa-mainnet"}),
        node_key: h(2),
        address: String::new(),
    };
    assert!(!wallet.touches_own(&chain, &s, &[])?);
    assert_eq!(
        wallet.deltas(&chain, &s, &[])?,
        json!({"upserts":[],"spent":[],"hints":[],"local_effect":false})
    );
    wallet.identity["network"] = json!("wrong-network");
    assert!(wallet.deltas(&chain, &s, &[]).is_err());
    // Nonempty work still authenticates the retained hints rather than silently
    // ignoring malformed state through the idle optimization.
    assert!(wallet.touches_own(&chain, &s, &[json!({})]).is_err());
    Ok(())
}
