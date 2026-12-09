use oracle_main::{
    indexer::IndexerReader,
    scheduler::{JobKey, Registry},
};
use rusqlite::{Connection, params};
use std::{collections::BTreeSet, sync::mpsc, thread, time::Instant};

fn exercise(job_count: usize) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("indexer.sqlite");
    let db = Connection::open(&path).unwrap();
    db.execute_batch(
        "PRAGMA journal_mode=WAL;
         CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
         CREATE TABLE jobs (id TEXT PRIMARY KEY, phase INTEGER NOT NULL, value TEXT NOT NULL);
         INSERT INTO meta VALUES ('schema_version', '1');
         INSERT INTO meta VALUES ('jobs_revision', '0');",
    )
    .unwrap();
    db.execute("INSERT INTO meta VALUES ('cursor', ?1)", ["aa".repeat(32)])
        .unwrap();
    let tx = db.unchecked_transaction().unwrap();
    for i in 0..job_count {
        let id = format!("{i:064x}");
        let value = serde_json::json!({
            "manifest": { "query_at": 10 },
            "current_outpoint": { "transactionId": "bb".repeat(32), "index": i }
        })
        .to_string();
        tx.execute(
            "INSERT INTO jobs VALUES (?1, ?2, ?3)",
            params![id, i % 2, value],
        )
        .unwrap();
    }
    tx.commit().unwrap();
    drop(db);

    let (change_tx, change_rx) = mpsc::channel::<()>();
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let writer_path = path.clone();
    let writer = thread::spawn(move || {
        let mut db = Connection::open(writer_path).unwrap();
        let mut revision = 0;
        while change_rx.recv().is_ok() {
            revision += 1;
            let tx = db.transaction().unwrap();
            // Change a projected job and its revision in the same commit.
            let id = format!("{:064x}", revision % job_count);
            tx.execute("UPDATE jobs SET phase = 1 - phase WHERE id = ?1", [&id])
                .unwrap();
            tx.execute(
                "UPDATE meta SET value = ?1 WHERE key = 'jobs_revision'",
                [revision.to_string()],
            )
            .unwrap();
            tx.commit().unwrap();
            done_tx.send(()).unwrap();
        }
    });
    let mut reader = IndexerReader::open(&path).unwrap();
    let mut registry = Registry::new(16);
    // Force changes between pages and verify each stale continuation is rejected.
    for generation in 0..8 {
        let page = reader.due_page(10, None, 16, None).unwrap();
        for row in &page.rows {
            assert!(registry.offer(
                JobKey {
                    id: row.id.clone(),
                    head: row.head.clone(),
                    generation
                },
                row.phase,
                row.first_seen_ms,
                false,
                Instant::now()
            ));
        }
        assert_eq!(registry.len(), 16);
        while let Some(key) = registry.dispatch(Instant::now()) {
            registry.finish(&key);
        }
        change_tx.send(()).unwrap();
        done_rx.recv().unwrap();
        assert!(
            reader
                .due_page(10, page.next.as_deref(), 16, Some(&page.version))
                .is_err()
        );
    }
    drop(change_tx);
    writer.join().unwrap();

    // Traverse a stable revision with a queue smaller than the input set.
    let mut seen = BTreeSet::new();
    let mut after = None;
    let mut version = None;
    loop {
        let page = reader
            .due_page(10, after.as_deref(), 16, version.as_ref())
            .unwrap();
        if version.is_none() {
            version = Some(page.version.clone());
        }
        for row in &page.rows {
            assert!(registry.offer(
                JobKey {
                    id: row.id.clone(),
                    head: row.head.clone(),
                    generation: 8
                },
                row.phase,
                row.first_seen_ms,
                false,
                Instant::now()
            ));
            assert!(registry.len() <= 16);
        }
        while let Some(key) = registry.dispatch(Instant::now()) {
            assert!(seen.insert(key.id.clone()));
            registry.finish(&key);
        }
        after = page.next;
        if after.is_none() {
            break;
        }
    }
    assert_eq!(seen.len(), job_count);
    assert!(registry.is_empty());
}

#[test]
fn paginated_registry_survives_revision_changes_at_300_and_1000_jobs() {
    exercise(300);
    exercise(1000);
}
