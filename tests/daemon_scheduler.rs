//! Scheduling must not execute contracts or connect RPC in observer mode.
use anyhow::{Result, bail};
use oracle_node::{
    chain::{Chain, rpc::Rpc},
    config::Config,
    daemon::Daemon,
};
use serde_json::{Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

struct NoRpc(AtomicUsize);
impl Rpc for NoRpc {
    fn call(&self, method: &str, _: &Value) -> Result<Value> {
        self.0.fetch_add(1, Ordering::SeqCst);
        bail!("unexpected scheduler RPC {method}")
    }
}

#[test]
fn observer_schedule_does_not_decode_or_validate_ready_job_hints() -> Result<()> {
    let root = tempfile::tempdir()?;
    let config = Config::from_value(
        &json!({
            "database":root.path().join("node.sqlite3"),
            "wallet":root.path().join("absent-wallet.json"),
            "compiler":concat!(env!("CARGO_MANIFEST_DIR"),"/bin/silverc"),
            "poll_seconds":20
        }),
        root.path(),
    )?;
    let rpc = Arc::new(NoRpc(AtomicUsize::new(0)));
    let chain = Chain::new(rpc.clone(), &config.compiler);
    let node = Daemon::new(config, chain, true)?;
    // Deliberately incomplete row: scheduling has no authority to authorize it.
    let db = rusqlite::Connection::open(root.path().join("node.sqlite3"))?;
    db.execute(
        "INSERT INTO fifty_heads VALUES(?,?,'ready',?)",
        rusqlite::params![
            "11".repeat(32),
            json!({"manifest":{"profile":"oracle-fifty-atomic/2","query_at":1},"job":null})
                .to_string(),
            "22".repeat(32)
        ],
    )?;
    assert_eq!(node.next_scan_delay()?, Duration::from_secs(20));
    assert_eq!(rpc.0.load(Ordering::SeqCst), 0);
    assert!(!root.path().join("absent-wallet.json").exists());
    Ok(())
}
