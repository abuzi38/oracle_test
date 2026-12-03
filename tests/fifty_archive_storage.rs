//! Real Store/SQLite acceptance, terminal deletion and recovery; no wallet or network.
use anyhow::Result;
use oracle_node::storage::Store;
use serde_json::{Value, json};
use std::path::Path;

fn h(n: u64) -> String {
    format!("{n:064x}")
}
fn record(id: u64, head: u64) -> Value {
    json!({"genesis_txid":h(100_000+id),"manifest":{"name":"preserved public result"},"job":{"outpoint":{"transactionId":h(head),"index":2},"state":{"data":"complete median and journal"}},"median":"123.45","count":50})
}
fn apply(s: &Store, anchor: u64, updates: Vec<Value>) -> Result<()> {
    let txids: Vec<_> = updates.iter().map(|u| u["txid"].clone()).collect();
    s.apply_scan(&json!({"cursor":h(anchor),"scan_anchors":[h(anchor)],"accepted_txids":txids,"fifty_updates":updates}))
}
fn update(id: u64, anchor: u64, status: &str) -> Value {
    json!({"job_id":h(id),"txid":h(1_000_000+anchor),"anchor":h(anchor),"status":status,"record":record(id,1_000_000+anchor)})
}
#[test]
fn more_than_256_closed_jobs_delete_old_results_but_keep_pending_inputs() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("archive.sqlite3");
    let s = Store::open(&path, None)?;
    apply(&s, 1, vec![])?;
    let mut anchor = 2;
    let node = h(999);
    let frozen = json!({"txid":h(9_000_000),"inputs":[{"txid":h(8_000_000),"index":0}],"immutable":"signed bytes retained"});
    for id in 1..=300 {
        apply(&s, anchor, vec![update(id, anchor, "ready")])?;
        if id == 1 {
            s.save_fifty_observation(
                &h(id),
                &node,
                &json!({"selected_value":"42","selected_source_index":0}),
            )?;
            s.prepare_fifty_admission(
                &h(id),
                &node,
                &record(id, 1_000_000 + anchor)["job"]["outpoint"],
                &frozen,
            )?;
        }
        anchor += 1;
        apply(&s, anchor, vec![update(id, anchor, "closed")])?;
        anchor += 1;
    }
    let status = Store::read_status(&path)?;
    assert_eq!(status["fifty_storage"]["archived_results"], 0);
    assert!(s.fifty_job_retired(&h(2))?);
    assert_eq!(status["fifty_storage"]["active_jobs"], 0);
    // The closed job with unresolved own financial work must stay hot.
    assert!(s.fifty_jobs()?.iter().any(|r| r["job_id"] == h(1)));
    assert_eq!(s.fifty_transactions()?[0]["payload"], frozen);
    assert!(s.reserved_inputs()?.contains(&(h(8_000_000), 0)));
    assert_eq!(
        s.fifty_observation(&h(1), &node)?.unwrap()["selected_value"],
        "42"
    );
    for id in 1..=300 {
        let canonical = s.fifty_head(&h(id))?;
        let public = Store::read_fifty_head(&path, &h(100_000 + id))?;
        assert_eq!(canonical, public);
        if s.fifty_job_retired(&h(id))? {
            assert!(public.is_none());
            assert!(s.fifty_job_retired(&h(100_000 + id))?);
        } else {
            assert_eq!(public.unwrap()["status"], "closed");
        }
    }
    // Recent closure still rewinds, while old deleted results stay retired.
    let last = anchor - 1;
    let snapshot = s.recovery_snapshot()?;
    s.recover_reorg_verified(&h(last), &[h(last)], &h(last - 1), &snapshot, &[], &[])?;
    assert_eq!(s.fifty_job(&h(300))?.unwrap()["status"], "ready");
    assert!(s.fifty_job(&h(2))?.is_none());
    assert!(s.fifty_job_retired(&h(2))?);
    assert_eq!(s.fifty_transactions()?[0]["payload"], frozen);
    assert!(s.reserved_inputs()?.contains(&(h(8_000_000), 0)));
    Ok(())
}
#[test]
fn active_overload_is_explicit_atomic_and_configurable() -> Result<()> {
    let s = Store::open(Path::new(":memory:"), Some(json!({"max_jobs":2})))?;
    apply(&s, 1, vec![])?;
    apply(&s, 2, vec![update(1, 2, "ready"), update(2, 2, "unknown")])?;
    let before = s.recovery_snapshot()?;
    let err = apply(&s, 3, vec![update(3, 3, "ready")]).unwrap_err();
    assert!(err.to_string().contains("active job capacity"));
    assert_eq!(s.recovery_snapshot()?, before);
    // A close frees active capacity in the same authoritative acceptance batch.
    apply(&s, 3, vec![update(1, 3, "closed"), update(3, 3, "ready")])?;
    assert_eq!(s.fifty_job(&h(3))?.unwrap()["status"], "ready");
    Ok(())
}
#[test]
fn deletion_waits_for_the_entire_retained_reorg_window() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("boundary.sqlite3");
    let s = Store::open(&path, None)?;
    apply(&s, 1, vec![update(1, 1, "ready")])?;
    apply(&s, 2, vec![update(1, 2, "closed")])?;
    for anchor in 3..=257 {
        apply(&s, anchor, vec![])?;
    }
    assert_eq!(
        Store::read_status(&path)?["fifty_storage"]["archived_results"],
        0
    );
    assert_eq!(s.fifty_jobs()?.len(), 1);
    assert!(!s.fifty_job_retired(&h(1))?);
    apply(&s, 258, vec![])?;
    assert_eq!(
        Store::read_status(&path)?["fifty_storage"]["archived_results"],
        0
    );
    assert!(s.fifty_jobs()?.is_empty());
    assert!(s.fifty_job(&h(1))?.is_none());
    assert!(s.fifty_job_retired(&h(1))?);
    s.close()?;
    let reopened = Store::open(&path, None)?;
    assert!(reopened.fifty_job_retired(&h(1))?);
    assert!(reopened.fifty_job_retired(&h(100_001))?);
    apply(&reopened, 259, vec![update(1, 259, "ready")])?;
    assert!(reopened.fifty_job(&h(1))?.is_none());
    Ok(())
}
#[test]
fn obsolete_archive_budget_does_not_block_terminal_deletion() -> Result<()> {
    let s = Store::open(
        Path::new(":memory:"),
        Some(json!({"max_fifty_archive_bytes":1})),
    )?;
    apply(&s, 1, vec![update(1, 1, "closed")])?;
    for anchor in 2..=257 {
        apply(&s, anchor, vec![])?;
    }
    assert_eq!(s.get_cursor()?.as_deref(), Some(h(257).as_str()));
    assert!(s.fifty_job(&h(1))?.is_none());
    assert!(s.fifty_job_retired(&h(1))?);
    Ok(())
}

#[test]
fn status_exposes_configured_near_capacity_without_mutating_the_database() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("warnings.sqlite3");
    let s = Store::open(&path, Some(json!({"max_jobs":2})))?;
    apply(&s, 1, vec![update(1, 1, "ready"), update(2, 1, "ready")])?;
    s.close()?;
    let before = std::fs::read(&path)?;
    let status = Store::read_status(&path)?;
    assert_eq!(status["fifty_storage"]["limits"]["max_jobs"], 2);
    assert!(
        status["fifty_storage"]["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["resource"] == "active_jobs")
    );
    assert_eq!(std::fs::read(&path)?, before);
    Ok(())
}

#[test]
fn a_pending_anchor_reclaim_pins_the_closed_head_even_without_fifty_outbox_links() -> Result<()> {
    let s = Store::open(Path::new(":memory:"), None)?;
    apply(&s, 1, vec![update(1, 1, "closed")])?;
    let payload = json!({"txid":h(90000),"inputs":[{"txid":h(1_000_001),"index":2}],"operation":"fifty-anchor-reclaim","immutable":"signed bytes"});
    s.save_wallet_transaction(&payload, "submitted")?;
    for anchor in 2..=257 {
        apply(&s, anchor, vec![])?;
    }
    assert_eq!(s.fifty_jobs()?.len(), 1);
    assert!(s.reserved_inputs()?.contains(&(h(1_000_001), 2)));
    assert_eq!(s.wallet_transactions(None)?[0]["payload"], payload);
    Ok(())
}

#[test]
fn terminal_source_choices_are_deleted_and_cannot_be_sampled_again() -> Result<()> {
    let s = Store::open(Path::new(":memory:"), Some(json!({"max_reports":2})))?;
    let node = h(999);
    let observation =
        json!({"selected_value":"42","selected_source_index":1,"observations":["original"]});
    apply(&s, 1, vec![update(1, 1, "ready")])?;
    s.save_fifty_observation(&h(1), &node, &observation)?;
    s.save_fifty_observation(&h(1), &h(998), &observation)?;
    apply(&s, 2, vec![update(1, 2, "closed")])?;
    for anchor in 3..=258 {
        apply(&s, anchor, vec![])?;
    }
    assert!(s.fifty_jobs()?.is_empty());
    assert!(s.fifty_observation(&h(1), &node)?.is_none());
    assert!(s.fifty_observation(&h(100_001), &node)?.is_none());
    assert!(s.fifty_job_retired(&h(1))?);
    assert!(
        s.save_fifty_observation(&h(1), &node, &observation)
            .is_err()
    );
    apply(&s, 259, vec![update(2, 259, "ready")])?;
    s.save_fifty_observation(&h(2), &node, &json!({"selected_value":"99"}))?;
    s.save_fifty_observation(&h(2), &h(998), &json!({"selected_value":"99"}))?;
    assert!(s.fifty_observation(&h(1), &node)?.is_none());
    Ok(())
}

#[test]
fn terminal_delete_failure_rolls_back_marker_job_and_scan_cursor() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("atomic-delete.sqlite3");
    let s = Store::open(&path, None)?;
    apply(&s, 1, vec![update(1, 1, "closed")])?;
    for anchor in 2..=256 {
        apply(&s, anchor, vec![])?;
    }
    let db = rusqlite::Connection::open(&path)?;
    db.execute_batch("CREATE TRIGGER fail_terminal_delete BEFORE DELETE ON fifty_heads BEGIN SELECT RAISE(ABORT,'injected terminal deletion failure'); END;")?;
    let before = s.recovery_snapshot()?;
    let error = apply(&s, 257, vec![]).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("injected terminal deletion failure")
    );
    assert_eq!(s.recovery_snapshot()?, before);
    assert!(!s.fifty_job_retired(&h(1))?);
    assert!(s.fifty_job(&h(1))?.is_some());
    assert_eq!(s.get_cursor()?.as_deref(), Some(h(256).as_str()));
    db.execute_batch("DROP TRIGGER fail_terminal_delete;")?;
    apply(&s, 257, vec![])?;
    assert!(s.fifty_job_retired(&h(1))?);
    assert!(s.fifty_job(&h(1))?.is_none());
    Ok(())
}
