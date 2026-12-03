//! Closed jobs are canceled locally; only bounded rollback evidence survives.
use anyhow::Result;
use oracle_node::storage::Store;
use serde_json::{Value, json};
use std::path::Path;
fn h(n: u64) -> String {
    format!("{n:064x}")
}
fn update(id: u64, anchor: u64, status: &str) -> Value {
    json!({"job_id":h(id),"txid":h(anchor+10000),"anchor":h(anchor),"status":status,
        "record":{"genesis_txid":h(id+100000),"manifest":{"profile":"oracle-fifty-atomic/2","query_at":0},
        "job":{"outpoint":{"transactionId":h(anchor+10000),"index":2}},"median":"123.45"}})
}
fn scan(s: &Store, anchor: u64, updates: Vec<Value>) -> Result<()> {
    let tx: Vec<_> = updates.iter().map(|u| u["txid"].clone()).collect();
    s.apply_scan(&json!({"cursor":h(anchor),"scan_anchors":[h(anchor)],"accepted_txids":tx,"fifty_updates":updates}))
}
#[test]
fn accepted_close_immediately_removes_execution_state_and_only_stops_unsent_work() -> Result<()> {
    let s = Store::open(Path::new(":memory:"), None)?;
    scan(&s, 1, vec![update(1, 1, "ready"), update(2, 1, "ready")])?;
    let node = h(999);
    s.save_fifty_observation(&h(1), &node, &json!({"selected_value":"42"}))?;
    s.save_fifty_observation(&h(2), &node, &json!({"selected_value":"42"}))?;
    let mut payloads = Vec::new();
    for (n, status) in [(1, "prepared"), (2, "submitted")] {
        let payload = json!({"txid":h(n+9000),"inputs":[{"txid":h(n+8000),"index":0}],"immutable":"signed bytes"});
        s.prepare_fifty_admission(
            &h(n),
            &node,
            &json!({"transactionId":h(10001),"index":2}),
            &payload,
        )?;
        if status == "submitted" {
            s.mark_wallet_transaction(&h(n + 9000), status)?;
        }
        payloads.push(payload);
    }
    scan(&s, 2, vec![update(1, 2, "closed"), update(2, 2, "closed")])?;
    assert!(s.fifty_jobs()?.is_empty());
    assert!(s.fifty_job(&h(1))?.is_none());
    assert!(s.fifty_observation(&h(1), &node)?.is_none());
    assert_eq!(s.fifty_job_execution_state(&h(1))?, "closed");
    assert_eq!(s.fifty_job_execution_state(&h(100001))?, "closed");
    let rows = s.wallet_transactions(None)?;
    assert_eq!(rows.len(), 2);
    for (i, payload) in payloads.iter().enumerate() {
        let row = rows.iter().find(|r| r["txid"] == payload["txid"]).unwrap();
        assert_eq!(&row["payload"], payload);
        assert_eq!(row["status"], if i == 0 { "expired" } else { "submitted" });
    }
    assert!(!s.reserved_inputs()?.contains(&(h(8001), 0)));
    assert!(s.reserved_inputs()?.contains(&(h(8002), 0)));
    assert!(
        s.save_fifty_observation(&h(1), &node, &json!({"selected_value":"99"}))
            .is_err()
    );
    Ok(())
}
#[test]
fn pruning_canceled_work_removes_only_financially_orphaned_job_links() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("node.sqlite3");
    let s = Store::open(&path, None)?;
    scan(&s, 1, (1..=3).map(|id| update(id, 1, "ready")).collect())?;
    let db = rusqlite::Connection::open(&path)?;
    let node = h(999);
    for id in 1..=3 {
        s.save_fifty_observation(&h(id), &node, &json!({"selected_value":"42"}))?;
        let payload = json!({"txid":h(id+9000),"inputs":[{"txid":h(id+8000),"index":0}],"immutable":"signed bytes"});
        s.prepare_fifty_admission(
            &h(id),
            &node,
            &json!({"transactionId":h(10001),"index":2}),
            &payload,
        )?;
        db.execute(
            "INSERT INTO fifty_receipts VALUES(?1,?2,?3)",
            rusqlite::params![h(id), node, h(id + 9000)],
        )?;
        if id == 2 {
            s.mark_wallet_transaction(&h(id + 9000), "submitted")?;
        }
        if id == 3 {
            // A signed repair variant remains financial evidence even after
            // its expired working transaction is pruned.
            db.execute(
                "INSERT INTO fifty_variants VALUES(?1,?1,?2)",
                rusqlite::params![h(id + 9000), serde_json::to_string(&payload)?],
            )?;
        }
    }
    scan(&s, 2, (1..=3).map(|id| update(id, 2, "closed")).collect())?;
    s.prune_expired(100)?;
    for table in ["fifty_receipts", "fifty_admissions"] {
        let linked = |id| -> rusqlite::Result<bool> {
            db.query_row(
                &format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE job_id=?)"),
                [h(id)],
                |row| row.get(0),
            )
        };
        assert!(!linked(1)?);
        assert!(linked(2)?);
        assert!(linked(3)?);
    }
    assert!(s.wallet_transaction(&h(9001))?.is_none());
    assert_eq!(
        s.wallet_transaction(&h(9002))?.unwrap()["status"],
        "submitted"
    );
    assert!(s.wallet_transaction(&h(9003))?.is_none());
    assert!(s.reserved_inputs()?.contains(&(h(8002), 0)));
    assert_eq!(
        db.query_row("SELECT count(*) FROM fifty_variants", [], |row| row
            .get::<_, i64>(0))?,
        1
    );
    Ok(())
}
#[test]
fn recent_close_reorg_restores_open_head_and_same_frozen_choice_then_forgets_everything()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("node.sqlite3");
    let s = Store::open(&path, None)?;
    scan(&s, 1, vec![update(1, 1, "ready")])?;
    let observation = json!({"selected_value":"42","selected_source_index":1});
    s.save_fifty_observation(&h(1), &h(999), &observation)?;
    scan(&s, 2, vec![update(1, 2, "closed")])?;
    let snapshot = s.recovery_snapshot()?;
    s.recover_reorg_verified(&h(2), &[h(2)], &h(1), &snapshot, &[], &[])?;
    assert_eq!(s.fifty_job_execution_state(&h(1))?, "ready");
    assert_eq!(s.fifty_observation(&h(1), &h(999))?, Some(observation));
    scan(&s, 2, vec![update(1, 2, "closed")])?;
    for anchor in 3..=258 {
        scan(&s, anchor, vec![])?;
    }
    assert_eq!(s.fifty_job_execution_state(&h(1))?, "missing");
    assert_eq!(s.fifty_job_execution_state(&h(100001))?, "missing");
    assert!(s.fifty_job(&h(1))?.is_none());
    assert!(s.fifty_observation(&h(1), &h(999))?.is_none());
    let db = rusqlite::Connection::open(&path)?;
    for table in [
        "fifty_heads",
        "fifty_events",
        "fifty_observations",
        "fifty_job_rejections",
    ] {
        assert_eq!(
            db.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r
                .get::<_, i64>(0))?,
            0
        );
    }
    assert_eq!(db.query_row("SELECT count(*) FROM sqlite_master WHERE type='table' AND name IN ('fifty_retired','fifty_closed_archive','fifty_refund_proofs','fifty_refund_events','fifty_retirement_quarantine')",[],|r|r.get::<_,i64>(0))?,0);
    s.close()?;
    assert_eq!(
        Store::open(&path, None)?.fifty_job_execution_state(&h(1))?,
        "missing"
    );
    Ok(())
}
#[test]
fn closed_rejection_is_purged_and_obsolete_archive_quota_cannot_block_close() -> Result<()> {
    let s = Store::open(
        Path::new(":memory:"),
        Some(json!({"max_fifty_archive_bytes":1})),
    )?;
    scan(&s, 1, vec![update(1, 1, "ready")])?;
    s.reject_fifty_job(&h(1), &h(999), "no_valid_numeric_sources")?;
    scan(&s, 2, vec![update(1, 2, "closed")])?;
    assert!(s.fifty_job_rejection(&h(1), &h(999))?.is_none());
    assert!(s.fifty_job(&h(1))?.is_none());
    assert_eq!(s.get_cursor()?, Some(h(2)));
    Ok(())
}
#[test]
fn close_delete_failure_rolls_back_head_choice_intent_and_cursor() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("node.sqlite3");
    let s = Store::open(&path, None)?;
    scan(&s, 1, vec![update(1, 1, "ready")])?;
    s.save_fifty_observation(&h(1), &h(999), &json!({"selected_value":"42"}))?;
    let db = rusqlite::Connection::open(&path)?;
    db.execute_batch("CREATE TRIGGER fail_close BEFORE DELETE ON fifty_heads BEGIN SELECT RAISE(ABORT,'injected close deletion'); END;")?;
    let before = s.recovery_snapshot()?;
    assert!(
        scan(&s, 2, vec![update(1, 2, "closed")])
            .unwrap_err()
            .to_string()
            .contains("injected close deletion")
    );
    assert_eq!(s.recovery_snapshot()?, before);
    assert_eq!(s.fifty_job_execution_state(&h(1))?, "ready");
    db.execute_batch("DROP TRIGGER fail_close;")?;
    scan(&s, 2, vec![update(1, 2, "closed")])?;
    assert!(s.fifty_job(&h(1))?.is_none());
    Ok(())
}
#[test]
fn old_unreleased_retention_tables_are_removed_without_touching_financial_outbox() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("node.sqlite3");
    let payload = json!({"txid":h(9),"inputs":[{"txid":h(8),"index":0}],"raw":"immutable"});
    let s = Store::open(&path, None)?;
    s.save_wallet_transaction(&payload, "submitted")?;
    s.close()?;
    let db = rusqlite::Connection::open(&path)?;
    for table in [
        "fifty_retired",
        "fifty_closed_archive",
        "fifty_refund_proofs",
        "fifty_refund_events",
        "fifty_retirement_quarantine",
    ] {
        db.execute_batch(&format!(
            "CREATE TABLE {table}(record TEXT); INSERT INTO {table} VALUES('obsolete');"
        ))?;
    }
    drop(db);
    let s = Store::open(&path, None)?;
    assert_eq!(s.wallet_transactions(None)?[0]["payload"], payload);
    assert!(s.reserved_inputs()?.contains(&(h(8), 0)));
    let db = rusqlite::Connection::open(&path)?;
    assert_eq!(db.query_row("SELECT count(*) FROM sqlite_master WHERE type='table' AND name IN ('fifty_retired','fifty_closed_archive','fifty_refund_proofs','fifty_refund_events','fifty_retirement_quarantine')",[],|r|r.get::<_,i64>(0))?,0);
    Ok(())
}
#[test]
fn lifetime_closed_jobs_do_not_leave_per_job_markers_or_archive_rows() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("node.sqlite3");
    let s = Store::open(&path, None)?;
    for n in 1..=300 {
        scan(&s, n, vec![update(n, n, "closed")])?;
    }
    assert!(s.fifty_jobs()?.is_empty());
    for n in 301..=556 {
        scan(&s, n, vec![])?;
    }
    let db = rusqlite::Connection::open(&path)?;
    assert_eq!(
        db.query_row("SELECT count(*) FROM fifty_events", [], |r| r
            .get::<_, i64>(0))?,
        0
    );
    assert_eq!(
        db.query_row("SELECT count(*) FROM fifty_heads", [], |r| r
            .get::<_, i64>(0))?,
        0
    );
    Ok(())
}

#[test]
fn upgrading_recent_closed_working_state_keeps_only_bounded_open_rollback_evidence() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("legacy.sqlite3");
    let s = Store::open(&path, None)?;
    scan(&s, 1, vec![update(1, 1, "ready")])?;
    let observation = json!({"selected_value":"42","selected_source_index":0});
    s.save_fifty_observation(&h(1), &h(999), &observation)?;
    s.close()?;
    let db = rusqlite::Connection::open(&path)?;
    let closed = update(1, 2, "closed")["record"].clone();
    db.execute(
        "UPDATE fifty_heads SET record=?,status='closed',anchor=? WHERE job_id=?",
        rusqlite::params![serde_json::to_string(&closed)?, h(2), h(1)],
    )?;
    db.execute(
        "INSERT INTO fifty_events(job_id,anchor,record,status) VALUES(?,?,?,'closed')",
        rusqlite::params![h(1), h(2), serde_json::to_string(&closed)?],
    )?;
    db.execute(
        "INSERT INTO scan_history(anchor,previous_anchor,epoch,affected) VALUES(?,?,0,1)",
        rusqlite::params![h(2), h(1)],
    )?;
    db.execute("UPDATE metadata SET value=? WHERE key='cursor'", [h(2)])?;
    drop(db);
    let s = Store::open(&path, None)?;
    assert!(s.fifty_job(&h(1))?.is_none());
    assert!(s.fifty_observation(&h(1), &h(999))?.is_none());
    let snapshot = s.recovery_snapshot()?;
    s.recover_reorg_verified(&h(2), &[h(2)], &h(1), &snapshot, &[], &[])?;
    assert_eq!(s.fifty_job_execution_state(&h(1))?, "ready");
    assert_eq!(s.fifty_observation(&h(1), &h(999))?, Some(observation));
    Ok(())
}

#[test]
fn closure_reorg_reprepares_only_proven_unsent_intent_and_rechecks_reservations() -> Result<()> {
    let s = Store::open(Path::new(":memory:"), None)?;
    scan(&s, 1, vec![update(1, 1, "ready"), update(2, 1, "ready")])?;
    for id in [1, 2] {
        s.save_fifty_observation(&h(id), &h(999), &json!({"selected_value":"42"}))?;
    }
    let payload =
        json!({"txid":h(9001),"inputs":[{"txid":h(8001),"index":0}],"immutable":"signed bytes"});
    let head = json!({"transactionId":h(10001),"index":2});
    s.prepare_fifty_admission(&h(1), &h(999), &head, &payload)?;
    scan(&s, 2, vec![update(1, 2, "closed")])?;
    let snapshot = s.recovery_snapshot()?;
    s.recover_reorg_verified(&h(2), &[h(2)], &h(1), &snapshot, &[], &[])?;
    let competitor = json!({"txid":h(9002),"inputs":[{"txid":h(8001),"index":0}]});
    s.save_wallet_transaction(&competitor, "prepared")?;
    assert!(
        s.prepare_fifty_admission(&h(1), &h(999), &head, &payload)
            .is_err()
    );
    assert_eq!(
        s.wallet_transaction(&h(9001))?.unwrap()["status"],
        "expired"
    );
    s.mark_wallet_transaction(&h(9002), "expired")?;
    assert!(s.prepare_fifty_admission(&h(1), &h(999), &head, &payload)?);
    assert_eq!(
        s.wallet_transaction(&h(9001))?.unwrap()["status"],
        "prepared"
    );
    assert!(s.reserved_inputs()?.contains(&(h(8001), 0)));
    s.mark_wallet_transaction(&h(9001), "submitted")?;
    scan(&s, 2, vec![update(1, 2, "closed")])?;
    assert_eq!(
        s.wallet_transaction(&h(9001))?.unwrap()["status"],
        "submitted"
    );
    let ordinary = json!({"txid":h(9003),"inputs":[{"txid":h(8003),"index":0}]});
    s.prepare_fifty_admission(&h(2), &h(999), &head, &ordinary)?;
    s.mark_wallet_transaction(&h(9003), "expired")?;
    assert!(!s.prepare_fifty_admission(&h(2), &h(999), &head, &ordinary)?);
    assert_eq!(
        s.wallet_transaction(&h(9003))?.unwrap()["status"],
        "expired"
    );
    Ok(())
}

#[test]
fn missing_execution_state_genesis_lookup_uses_the_bounded_journal_index() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("query-plan.sqlite3");
    let s = Store::open(&path, None)?;
    scan(&s, 1, vec![update(1, 1, "ready")])?;
    scan(&s, 2, vec![update(1, 2, "closed")])?;
    assert_eq!(s.fifty_job_execution_state(&h(100001))?, "closed");
    let db = rusqlite::Connection::open(&path)?;
    let detail: String = db.query_row(
        "EXPLAIN QUERY PLAN SELECT status FROM fifty_events
        WHERE json_extract(record,'$.genesis_txid')=?1 ORDER BY sequence DESC LIMIT 1",
        [h(100001)],
        |row| row.get(3),
    )?;
    assert!(detail.contains("fifty_events_genesis"), "{detail}");
    Ok(())
}
