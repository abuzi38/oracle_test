//! Recovery of API observations before transaction construction.
use oracle_node::storage::Store;
use serde_json::{Value, json};
fn manifest() -> Value {
    oracle_node::job_builder::make_manifest(&json!({"name":"Observation fixture","query_at":1800000000u64,"sources":[{"url":"https://api.example.com/value","profile":"get-json/1","select":{"kind":"pointer","path":"/value"},"as":"json","stamp":null}]}),"1b84c5567b126440995d3ed5aaba0565d71e1834604819ff9c17f5e9d5dd078f",1800000000,&"22".repeat(32)).unwrap()
}

// Historical storage shape is seeded directly: this exercises generic journal
// semantics, without enabling a removed on-chain profile in production.
fn seed(path: &std::path::Path, id: &str) -> anyhow::Result<()> {
    let db = rusqlite::Connection::open(path)?;
    db.execute("INSERT INTO jobs(job_id,manifest,discovered_txid,discovered_anchor,snapshot_cursor) VALUES(?1,?2,?1,?3,?3)",rusqlite::params![id,serde_json::to_string(&manifest())?,"22".repeat(32)])?;
    Ok(())
}

#[test]
fn collected_values_survive_restart_and_are_never_replaced() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("state.sqlite3");
    let id = "11".repeat(32);
    let first =
        json!({"collected_at":1800000000,"observations":[{"value":"1.230000000000000000e-8"}]});
    let record;
    {
        let store = Store::open(&path, None)?;
        seed(&path, &id)?;
        record = store.jobs()?.remove(0);
        store.save_collected_round(&id, 0, &record, &first, 1800000300)?;
    }
    let store = Store::open(&path, None)?;
    store.save_collected_round(
        &id,
        0,
        &record,
        &json!({"observations":["replacement"]}),
        1800000300,
    )?;
    assert_eq!(
        store.collected_round(&id, 0)?.unwrap()["observation"],
        first
    );
    assert_eq!(store.pending_collected_rounds(1800000299)?.len(), 1);
    assert!(store.pending_collected_rounds(1800000300)?.is_empty());
    assert!(store.reserved_inputs()?.is_empty());
    Ok(())
}

#[test]
fn signed_report_supersedes_unsigned_observation_and_changed_origin_is_rejected()
-> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("historical-storage.sqlite3");
    let store = Store::open(&path, None)?;
    let id = "11".repeat(32);
    seed(&path, &id)?;
    let record = store.jobs()?.remove(0);
    let mut bad = record.clone();
    bad["discovered_anchor"] = json!("33".repeat(32));
    assert!(
        store
            .save_collected_round(&id, 0, &bad, &json!({}), 1800000300)
            .is_err()
    );
    store.save_collected_round(&id, 0, &record, &json!({"values":["x"]}), 1800000300)?;
    store.prepare_report(&id, 0, &json!({"txid":"44".repeat(32),"inputs":[]}))?;
    assert!(store.pending_collected_rounds(1800000001)?.is_empty());
    assert!(store.get_report(&id, 0)?.is_some());
    Ok(())
}
