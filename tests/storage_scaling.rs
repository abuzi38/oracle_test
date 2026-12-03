//! Real SQLite scale/capacity regressions; synthetic public heads, no RPC or wallet.
use anyhow::Result;
use oracle_node::storage::Store;
use serde_json::{Value, json};
use std::{collections::BTreeSet, path::Path};

fn h(n: u64) -> String {
    format!("{n:064x}")
}
fn record(id: u64, query: u64) -> Value {
    json!({
        "genesis_txid":h(100_000+id),
        "manifest":{"profile":"oracle-fifty-atomic/2","query_at":query},
        "job":{"outpoint":{"transactionId":h(1_000_000+id),"index":0}},
    })
}
fn apply(s: &Store, anchor: u64, count: u64) -> Result<()> {
    let updates: Vec<_> = (1..=count)
        .map(|id| {
            json!({
                "job_id":h(id),"txid":h(1_000_000+id),"anchor":h(anchor),"status":"ready",
                "record":record(id,100),
            })
        })
        .collect();
    let accepted: Vec<_> = updates.iter().map(|u| u["txid"].clone()).collect();
    s.apply_scan(&json!({"cursor":h(anchor),"scan_anchors":[h(anchor)],
        "accepted_txids":accepted,"fifty_updates":updates}))
}
#[test]
fn defaults_accept_more_than_4096_active_jobs_without_losing_cursor_or_heads() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("node.sqlite3");
    let store = Store::open(&path, None)?;
    apply(&store, 1, 4200)?;
    assert_eq!(store.get_cursor()?.as_deref(), Some(h(1).as_str()));
    assert_eq!(store.counts()?["fifty_jobs"], 4200);
    assert_eq!(
        store.fifty_head(&h(4200))?.unwrap()["record"],
        record(4200, 100)
    );
    let status = Store::read_status(&path)?;
    assert_eq!(status["fifty_storage"]["limits"]["max_jobs"], 0);
    assert_eq!(status["fifty_storage"]["limits"]["max_db_bytes"], 0);
    assert!(
        status["fifty_storage"]["warnings"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    store.close()?;
    let store = Store::open(&path, None)?;
    assert_eq!(store.counts()?["fifty_jobs"], 4200);
    Ok(())
}
#[test]
fn zero_disables_only_aggregate_budgets_and_explicit_caps_still_roll_back() -> Result<()> {
    let unlimited = Store::open(
        Path::new(":memory:"),
        Some(json!({
            "max_jobs":0,"max_reports":0,"max_db_bytes":0,"max_fifty_archive_bytes":0,
        })),
    )?;
    apply(&unlimited, 1, 300)?;
    let capped = Store::open(Path::new(":memory:"), Some(json!({"max_jobs":2})))?;
    let error = apply(&capped, 1, 3).unwrap_err();
    assert!(error.to_string().contains("active job capacity"));
    assert!(capped.get_cursor()?.is_none());
    assert_eq!(capped.counts()?["fifty_jobs"], 0);
    for invalid in [
        json!({"max_jobs":-1}),
        json!({"max_report_bytes":0}),
        json!({"typo":1}),
    ] {
        assert!(Store::open(Path::new(":memory:"), Some(invalid)).is_err());
    }
    Ok(())
}
#[test]
fn keyset_pages_are_bounded_fair_and_future_jobs_remain_scheduled() -> Result<()> {
    let store = Store::open(Path::new(":memory:"), None)?;
    apply(&store, 1, 501)?;
    let future = record(502, 200);
    store.apply_scan(&json!({"cursor":h(2),"scan_anchors":[h(2)],
    "accepted_txids":[h(1_000_502)],"fifty_updates":[{
        "job_id":h(502),"txid":h(1_000_502),"anchor":h(2),"status":"ready","record":future,
    }]}))?;
    let mut seen = BTreeSet::new();
    let mut after = None;
    for _ in 0..8 {
        let page = store.fifty_ready_jobs(after.as_deref(), 64, 100)?;
        assert_eq!(page.len(), 64);
        assert_eq!(
            page.iter()
                .map(|r| r["job_id"].as_str().unwrap())
                .collect::<BTreeSet<_>>()
                .len(),
            64
        );
        for row in &page {
            seen.insert(row["job_id"].as_str().unwrap().to_owned());
        }
        after = page
            .last()
            .map(|r| r["job_id"].as_str().unwrap().to_owned());
    }
    assert_eq!(seen.len(), 501);
    assert!(!seen.contains(&h(502)));
    assert_eq!(store.next_fifty_query(100)?, Some(200));
    assert_eq!(store.next_fifty_query(200)?, None);
    assert!(store.has_fifty_due(100)?);
    assert!(!store.has_fifty_due(99)?);
    assert!(store.fifty_ready_jobs(None, 0, 100).is_err());
    Ok(())
}
#[test]
fn reopening_a_database_over_64mib_has_no_default_size_gate() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("large.sqlite3");
    Store::open(&path, None)?.close()?;
    let db = rusqlite::Connection::open(&path)?;
    db.execute_batch("CREATE TABLE fixture_padding(value BLOB); INSERT INTO fixture_padding VALUES(zeroblob(67112960));")?;
    drop(db);
    assert!(std::fs::metadata(&path)?.len() > 64 * 1024 * 1024);
    let store = Store::open(&path, None)?;
    apply(&store, 1, 1)?;
    store.close()?;
    assert!(Store::open(&path, Some(json!({"max_db_bytes":64*1024*1024}))).is_err());
    Ok(())
}
#[test]
fn pending_query_keeps_confirmed_payloads_out_of_the_worker_queue() -> Result<()> {
    let store = Store::open(Path::new(":memory:"), None)?;
    apply(&store, 1, 4)?;
    for id in 1..=4 {
        let payload = json!({"txid":h(9_000_000+id),"inputs":[]});
        store.prepare_fifty_activation(
            &h(id),
            &h(900),
            &record(id, 100)["job"]["outpoint"],
            &payload,
        )?;
    }
    store.mark_wallet_transaction(&h(9_000_002), "submitted")?;
    store.mark_wallet_transaction(&h(9_000_003), "submitted")?;
    store.mark_wallet_transaction(&h(9_000_003), "confirmed")?;
    store.mark_wallet_transaction(&h(9_000_004), "expired")?;
    let pending = store.fifty_pending_transactions()?;
    assert_eq!(pending.len(), 2);
    assert!(
        pending
            .iter()
            .all(|r| r["status"] == "prepared" || r["status"] == "submitted")
    );
    assert_eq!(store.fifty_transactions()?.len(), 4);
    Ok(())
}
