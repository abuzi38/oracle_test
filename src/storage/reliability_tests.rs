//! Fault and restart tests with synthetic public heads and isolated SQLite files.
use super::*;
fn h(n: u64) -> String {
    format!("{n:064x}")
}
fn ready(s: &Store, id: u64, anchor: u64) -> Result<()> {
    s.apply_fifty_updates(&[json!({"job_id":h(id),"anchor":h(anchor),"status":"ready",
        "record":{"job":{"outpoint":{"transactionId":h(id),"index":0}},
            "manifest":{"profile":crate::fifty_manifest::PROFILE_V2,"query_at":100}}})])
}

#[test]
fn terminal_source_failure_survives_restart_reorg_and_readvertisement() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("node.sqlite3");
    let s = Store::open(&path, None)?;
    ready(&s, 1, 10)?;
    ready(&s, 2, 10)?;
    s.reject_fifty_job(&h(1), &h(900), "no_valid_numeric_sources")?;
    s.reject_fifty_job(&h(1), &h(900), "no_valid_numeric_sources")?;
    assert!(
        s.save_fifty_observation(&h(1), &h(900), &json!({"selected_value":"42"}))
            .is_err()
    );
    s.rewind_fifty(&[h(10)])?;
    ready(&s, 1, 11)?;
    ready(&s, 2, 11)?;
    s.close()?;
    let s = Store::open(&path, None)?;
    assert!(s.fifty_job_rejection(&h(1), &h(900))?.is_some());
    let jobs = s.fifty_ready_jobs(None, 64, 100)?;
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0]["job_id"], h(2));
    s.reject_fifty_job(&h(2), &h(900), "no_valid_numeric_sources")?;
    assert!(!s.has_fifty_due(100)?);
    assert_eq!(s.next_fifty_query(0)?, None);
    Ok(())
}

#[test]
fn completed_selection_can_freeze_after_head_reorg_but_cannot_authorize_spend() -> Result<()> {
    let s = Store::open(Path::new(":memory:"), None)?;
    ready(&s, 1, 10)?;
    s.rewind_fifty(&[h(10)])?;
    let observation = json!({"selected_value":"-42.5","selected_source_index":0});
    assert_eq!(
        s.save_fifty_observation(&h(1), &h(900), &observation)?,
        observation
    );
    assert!(
        s.reject_fifty_job(&h(1), &h(900), "no_valid_numeric_sources")
            .is_err()
    );
    assert!(
        s.prepare_fifty_admission(
            &h(1),
            &h(900),
            &json!({"transactionId":h(1),"index":0}),
            &json!({"txid":h(50),"inputs":[]})
        )
        .is_err()
    );
    ready(&s, 1, 11)?;
    assert_eq!(s.fifty_observation(&h(1), &h(900))?, Some(observation));
    Ok(())
}

#[test]
fn sqlite_full_rolls_back_all_changes_preserves_cause_and_recovers() -> Result<()> {
    let s = Store::open(Path::new(":memory:"), None)?;
    s.db.execute_batch("CREATE TABLE fault_padding(value BLOB)")?;
    let pages: i64 = s.db.query_row("PRAGMA page_count", [], |r| r.get(0))?;
    s.db.execute_batch(&format!("PRAGMA max_page_count={pages}"))?;
    let error = s
        .write(|| {
            s.set_meta("cursor", &h(1))?;
            s.db.execute("INSERT INTO fault_padding VALUES(zeroblob(1048576))", [])?;
            Ok(())
        })
        .unwrap_err();
    assert!(error.chain().any(|e| e.downcast_ref::<rusqlite::Error>().is_some_and(|e|
        matches!(e,rusqlite::Error::SqliteFailure(code,_) if code.code==rusqlite::ErrorCode::DiskFull))),"{error:#}");
    assert!(s.db.is_autocommit());
    assert!(s.get_cursor()?.is_none());
    assert_eq!(
        s.db.query_row("SELECT count(*) FROM fault_padding", [], |r| r
            .get::<_, i64>(0))?,
        0
    );
    s.db.execute_batch("PRAGMA max_page_count=10000")?;
    s.write(|| s.set_meta("cursor", &h(2)))?;
    assert_eq!(s.get_cursor()?.as_deref(), Some(h(2).as_str()));
    Ok(())
}

#[test]
fn reversible_conflict_intent_survives_prune_until_reorg_or_finality() -> Result<()> {
    let s = Store::open(Path::new(":memory:"), None)?;
    ready(&s, 1, 10)?;
    s.db.execute("INSERT INTO scan_history VALUES(?,NULL,0,1)", [h(10)])?;
    let point = json!({"transactionId":h(1),"index":0});
    let payload = json!({"txid":h(20),"inputs":[point]});
    s.prepare_fifty_activation(&h(1), &h(900), &point, &payload)?;
    s.apply_fifty_cells(&[json!({"txid":h(30),"accepting_block":h(10),
        "transaction":{"inputs":[{"previousOutpoint":point}]}})])?;
    assert_eq!(s.wallet_transaction(&h(20))?.unwrap()["status"], "expired");
    s.prune_expired(1000)?;
    assert!(s.wallet_transaction(&h(20))?.is_some());
    s.rewind_fifty(&[h(10)])?;
    assert_eq!(
        s.wallet_transaction(&h(20))?.unwrap()["status"],
        "submitted"
    );
    assert_eq!(s.reserved_inputs()?.len(), 1);
    Ok(())
}

#[test]
fn targeted_wallet_queries_do_not_decode_unrelated_history() -> Result<()> {
    let s = Store::open(Path::new(":memory:"), None)?;
    s.db.execute(
        "INSERT INTO wallet_transactions VALUES(?,'invalid historical JSON','confirmed')",
        [h(1)],
    )?;
    s.save_wallet_transaction(&json!({"txid":h(2),"inputs":[]}), "prepared")?;
    assert_eq!(s.wallet_transactions(Some(&["prepared"]))?.len(), 1);
    assert!(s.wallet_transactions(Some(&[]))?.is_empty());
    assert_eq!(s.wallet_transaction(&h(2))?.unwrap()["status"], "prepared");
    assert!(s.wallet_transaction(&h(1)).is_err());
    assert!(s.wallet_transaction(&h(3))?.is_none());
    Ok(())
}

#[test]
fn background_compaction_does_not_wait_for_a_wal_reader() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("node.sqlite3");
    let s = Store::open(&path, None)?;
    s.set_meta("reader_fixture", "before")?;
    let reader = Connection::open(&path)?;
    reader.execute_batch("BEGIN; SELECT * FROM metadata;")?;
    s.set_meta("reader_fixture", "after")?;
    let started = std::time::Instant::now();
    s.compact()?;
    assert!(started.elapsed() < Duration::from_secs(2));
    reader.execute_batch("ROLLBACK")?;
    assert_eq!(s.meta("reader_fixture")?.as_deref(), Some("after"));
    Ok(())
}

#[test]
fn rejected_job_retirement_waits_for_reorg_and_financial_pins() -> Result<()> {
    let s = Store::open(Path::new(":memory:"), None)?;
    ready(&s, 1, 10)?;
    s.db.execute("INSERT INTO scan_history VALUES(?,NULL,0,1)", [h(10)])?;
    s.reject_fifty_job(&h(1), &h(900), "no_valid_numeric_sources")?;
    s.prune_fifty_history()?;
    assert!(s.fifty_job(&h(1))?.is_some());
    let input = json!({"transactionId":h(1),"index":0});
    s.prepare_fifty_activation(
        &h(1),
        &h(900),
        &input,
        &json!({"txid":h(20),"inputs":[input]}),
    )?;
    s.db.execute("DELETE FROM scan_history", [])?;
    s.prune_fifty_history()?;
    assert!(s.fifty_job(&h(1))?.is_some());
    s.db.execute("UPDATE wallet_transactions SET status='expired'", [])?;
    s.prune_expired(1000)?;
    s.prune_fifty_history()?;
    assert!(s.fifty_job(&h(1))?.is_none());
    assert!(s.fifty_job_rejection(&h(1), &h(900))?.is_some());
    ready(&s, 1, 11)?;
    assert!(s.fifty_job(&h(1))?.is_none());
    s.reject_fifty_job(&h(1), &h(900), "no_valid_numeric_sources")?;
    assert!(s.fifty_ready_jobs(None, 64, 100)?.is_empty());
    Ok(())
}

#[test]
fn malformed_schedule_hints_do_not_block_valid_jobs() -> Result<()> {
    let s = Store::open(Path::new(":memory:"), None)?;
    ready(&s, 1, 10)?;
    for (offset, query) in [json!("tomorrow"), json!(100.5), json!(-1), Value::Null]
        .into_iter()
        .enumerate()
    {
        let id = offset as u64 + 2;
        let record =
            json!({"manifest":{"profile":crate::fifty_manifest::PROFILE_V2,"query_at":query}});
        s.db.execute(
            "INSERT INTO fifty_heads VALUES(?,?,'ready',?)",
            params![h(id), serde_json::to_string(&record)?, h(10)],
        )?;
    }
    assert_eq!(s.next_fifty_query(0)?, Some(100));
    assert!(!s.has_fifty_due(99)?);
    assert!(s.has_fifty_due(100)?);
    let jobs = s.fifty_ready_jobs(None, 64, 100)?;
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0]["job_id"], h(1));
    assert_eq!(s.next_fifty_query(100)?, None);
    Ok(())
}
