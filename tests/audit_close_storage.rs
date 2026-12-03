//! Independent regressions for supported close/reorg interleavings.
use anyhow::Result;
use oracle_node::storage::Store;
use serde_json::{Value, json};
use std::path::Path;

fn h(n: u64) -> String {
    format!("{n:064x}")
}
fn update(anchor: u64, status: &str) -> Value {
    json!({"job_id":h(900),"txid":h(anchor+10000),"anchor":h(anchor),"status":status,
        "record":{"genesis_txid":h(800),"manifest":{"profile":"oracle-fifty-atomic/2","query_at":0},
        "job":{"outpoint":{"transactionId":h(anchor+10000),"index":2}}}})
}
fn scan(store: &Store, anchor: u64, updates: Vec<Value>) -> Result<()> {
    let txids: Vec<_> = updates.iter().map(|u| u["txid"].clone()).collect();
    store.apply_scan(&json!({"cursor":h(anchor),"scan_anchors":[h(anchor)],
        "accepted_txids":txids,"fifty_updates":updates}))
}

#[test]
fn accepted_genesis_replay_after_close_reorg_preserves_original_source_choice() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("node.sqlite3");
    let store = Store::open(&path, None)?;
    scan(&store, 1, vec![])?;
    scan(&store, 2, vec![update(2, "ready")])?;
    let choice = json!({"selected_value":"42","selected_source_index":1});
    store.save_fifty_observation(&h(900), &h(999), &choice)?;
    scan(&store, 3, vec![update(3, "closed")])?;
    assert!(store.fifty_job(&h(900))?.is_none());
    let snapshot = store.recovery_snapshot()?;
    store.recover_reorg_verified(&h(3), &[h(3), h(2)], &h(1), &snapshot, &[], &[])?;
    assert_eq!(store.fifty_job_execution_state(&h(900))?, "unknown");
    assert_eq!(
        store.fifty_observation(&h(900), &h(999))?,
        Some(choice.clone())
    );
    assert!(
        store
            .prepare_fifty_admission(
                &h(900),
                &h(999),
                &update(2, "ready")["record"]["job"]["outpoint"],
                &json!({"txid":h(777),"inputs":[]})
            )
            .is_err()
    );
    store.close()?;
    let store = Store::open(&path, None)?;
    assert_eq!(store.fifty_job_execution_state(&h(900))?, "unknown");
    // The identical canonical genesis becomes accepted again. Neither this
    // replay nor its prior temporary closure permits another random draw.
    scan(&store, 2, vec![update(2, "ready")])?;
    assert_eq!(
        store.fifty_observation(&h(900), &h(999))?,
        Some(choice.clone())
    );
    // A second close must freeze the restored decision, and final closure must
    // still release all local job data at the existing history boundary.
    scan(&store, 3, vec![update(3, "closed")])?;
    let snapshot = store.recovery_snapshot()?;
    store.recover_reorg_verified(&h(3), &[h(3)], &h(2), &snapshot, &[], &[])?;
    assert_eq!(store.fifty_observation(&h(900), &h(999))?, Some(choice));
    scan(&store, 3, vec![update(3, "closed")])?;
    for anchor in 4..=259 {
        scan(&store, anchor, vec![])?;
    }
    assert_eq!(store.fifty_job_execution_state(&h(900))?, "missing");
    assert!(store.fifty_observation(&h(900), &h(999))?.is_none());
    let db = rusqlite::Connection::open(&path)?;
    assert_eq!(
        db.query_row("SELECT count(*) FROM fifty_events", [], |row| row
            .get::<_, i64>(0))?,
        0
    );
    Ok(())
}

#[test]
fn closure_reorg_to_earlier_open_state_preserves_original_source_choice() -> Result<()> {
    let store = Store::open(Path::new(":memory:"), None)?;
    scan(&store, 1, vec![update(1, "ready")])?;
    let choice = json!({"selected_value":"42","selected_source_index":1});
    store.save_fifty_observation(&h(900), &h(999), &choice)?;
    scan(&store, 2, vec![update(2, "ready")])?;
    scan(&store, 3, vec![update(3, "closed")])?;
    let snapshot = store.recovery_snapshot()?;
    store.recover_reorg_verified(&h(3), &[h(3), h(2)], &h(1), &snapshot, &[], &[])?;
    // The original accepted job remains ready. Only its later successor and
    // closure disappeared; losing the choice here permits a second draw.
    assert_eq!(store.fifty_job_execution_state(&h(900))?, "ready");
    assert_eq!(store.fifty_observation(&h(900), &h(999))?, Some(choice));
    Ok(())
}

#[test]
fn closure_reorg_preserves_terminal_invalid_source_decision() -> Result<()> {
    let store = Store::open(Path::new(":memory:"), None)?;
    scan(&store, 1, vec![update(1, "ready")])?;
    store.reject_fifty_job(&h(900), &h(999), "no_valid_numeric_sources")?;
    let decision = store.fifty_job_rejection(&h(900), &h(999))?;
    assert!(decision.is_some());
    scan(&store, 2, vec![update(2, "closed")])?;
    assert!(store.fifty_job_rejection(&h(900), &h(999))?.is_none());
    let snapshot = store.recovery_snapshot()?;
    store.recover_reorg_verified(&h(2), &[h(2)], &h(1), &snapshot, &[], &[])?;
    assert_eq!(store.fifty_job_execution_state(&h(900))?, "ready");
    assert_eq!(store.fifty_job_rejection(&h(900), &h(999))?, decision);
    assert!(
        store
            .save_fifty_observation(&h(900), &h(999), &json!({"selected_value":"99"}))
            .is_err()
    );
    scan(&store, 2, vec![update(2, "closed")])?;
    Ok(())
}

#[test]
fn genesis_reorg_preserves_terminal_rejection_without_authorizing_work() -> Result<()> {
    let store = Store::open(Path::new(":memory:"), None)?;
    scan(&store, 1, vec![])?;
    scan(&store, 2, vec![update(2, "ready")])?;
    store.reject_fifty_job(&h(900), &h(999), "no_valid_numeric_sources")?;
    let decision = store.fifty_job_rejection(&h(900), &h(999))?;
    scan(&store, 3, vec![update(3, "closed")])?;
    let snapshot = store.recovery_snapshot()?;
    store.recover_reorg_verified(&h(3), &[h(3), h(2)], &h(1), &snapshot, &[], &[])?;
    assert_eq!(store.fifty_job_execution_state(&h(900))?, "unknown");
    assert_eq!(store.fifty_job_rejection(&h(900), &h(999))?, decision);
    scan(&store, 2, vec![update(2, "ready")])?;
    assert_eq!(store.fifty_job_rejection(&h(900), &h(999))?, decision);
    assert!(
        store
            .save_fifty_observation(&h(900), &h(999), &json!({"selected_value":"99"}))
            .is_err()
    );
    Ok(())
}
