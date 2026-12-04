use oracle_node::{fifty_manifest, storage::Store};
use serde_json::json;

fn settings() -> serde_json::Value {
    json!({"name":"Scheduled query","query_at":1_800_000_000u64,"sources":[{"url":"https://api.example.com/data","profile":"get-json/1","select":{"kind":"pointer","path":"/price"},"as":"json","stamp":null}]})
}
const KEY: &str = "1b84c5567b126440995d3ed5aaba0565d71e1834604819ff9c17f5e9d5dd078f";
#[test]
fn new_jobs_default_to_server_clock_without_changing_the_requested_time() -> anyhow::Result<()> {
    let manifest = fifty_manifest::make_manifest(&settings(), KEY, &"22".repeat(32))?;
    assert_eq!(manifest["profile"], "oracle-fifty-atomic/3");
    assert_eq!(manifest["query_at"], 1_800_000_000u64);
    Ok(())
}
#[test]
fn both_clock_profiles_preserve_canonical_manifest_bindings() -> anyhow::Result<()> {
    for profile in ["oracle-fifty-atomic/2", "oracle-fifty-atomic/3"] {
        let mut settings = settings();
        settings["profile"] = profile.into();
        let manifest = fifty_manifest::make_manifest(&settings, KEY, &"22".repeat(32))?;
        let old_hash = fifty_manifest::hash(&manifest)?;
        let mut altered = manifest.clone();
        altered["query_at"] = json!(1_800_000_001u64);
        assert_ne!(old_hash, fifty_manifest::hash(&altered)?);
        assert_eq!(manifest["profile"], profile);
    }
    Ok(())
}
#[test]
fn both_profiles_are_scheduled_by_server_seconds_at_the_exact_due_boundary() -> anyhow::Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("clock.sqlite3");
    let store = Store::open(&path, None)?;
    let db = rusqlite::Connection::open(path)?;
    for (i, profile) in ["oracle-fifty-atomic/2", "oracle-fifty-atomic/3"]
        .into_iter()
        .enumerate()
    {
        db.execute(
            "INSERT INTO fifty_heads VALUES(?,?,?,?)",
            rusqlite::params![
                format!("{:064x}", i + 1),
                json!({"manifest":{"profile":profile,"query_at":1_800_000_000u64}}).to_string(),
                "ready",
                "11".repeat(32)
            ],
        )?;
    }
    assert!(!store.has_executor_work(1_799_999_999)?);
    assert_eq!(store.next_fifty_query(1_799_999_999)?, Some(1_800_000_000));
    assert_eq!(store.fifty_ready_jobs(None, 64, 1_799_999_999)?.len(), 0);
    assert_eq!(store.fifty_ready_jobs(None, 64, 1_800_000_000)?.len(), 2);
    assert!(store.has_executor_work(1_800_000_000)?);
    assert!(store.has_fifty_due(1_800_000_000)?);
    assert_eq!(store.next_fifty_query(1_800_000_000)?, None);
    Ok(())
}
