use super::*;
fn h(n: u64) -> String {
    format!("{n:064x}")
}
#[test]
fn pending_pages_bound_decoding_and_wrap_without_hiding_global_stake_owner() -> Result<()> {
    let store = Store::open(Path::new(":memory:"), None)?;
    store.write(|| {
        for id in 1..=101 {
            let payload = if id == 101 {
                json!({})
            } else {
                json!({"fifty_activation_request":{}})
            };
            store.db.execute(
                "INSERT INTO wallet_transactions VALUES(?,?,'submitted')",
                params![h(id), canonical(&payload)?],
            )?;
            store.db.execute(
                "INSERT INTO fifty_receipts VALUES(?,?,?)",
                params![h(id + 1000), h(900), h(id)],
            )?;
        }
        store.db.execute(
            "INSERT INTO wallet_transactions VALUES(?,?,'submitted')",
            params![h(200), "{}"],
        )?;
        Ok(())
    })?;
    let first = store.fifty_pending_page(None, 64)?;
    assert_eq!(first.len(), 64);
    assert_eq!(first[0]["txid"], h(1));
    assert_eq!(first[63]["txid"], h(64));
    assert_eq!(store.fifty_pending_summary()?, (100, true));
    assert!(store.fifty_job_pending(&h(1101))?);
    let second = store.fifty_pending_page(Some(&h(64)), 64)?;
    assert_eq!(second.len(), 64);
    assert_eq!(second[0]["txid"], h(65));
    assert_eq!(second[36]["txid"], h(101));
    assert_eq!(second[37]["txid"], h(1));
    let ids: BTreeSet<_> = second
        .iter()
        .map(|row| row["txid"].as_str().unwrap())
        .collect();
    assert_eq!(ids.len(), 64);
    let manual = store.operator_pending_page(None, 64)?;
    assert_eq!(manual.len(), 1);
    assert_eq!(manual[0]["txid"], h(200));
    assert!(!store.fifty_job_pending(&h(1200))?);
    Ok(())
}
