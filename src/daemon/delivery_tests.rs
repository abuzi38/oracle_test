//! Persisted observation retry through a production publisher and process restart.
use super::*;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
struct FeeOutage {
    inner: Arc<ConsensusFixture>,
    failed: AtomicBool,
    failures: AtomicUsize,
}
impl Rpc for FeeOutage {
    fn call(&self, method: &str, params: &Value) -> Result<Value> {
        if method == "getFeeEstimate" && self.failed.load(Ordering::SeqCst) {
            self.failures.fetch_add(1, Ordering::SeqCst);
            anyhow::bail!("synthetic fee service outage");
        }
        self.inner.call(method, params)
    }
}
fn wait(mut condition: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(8);
    while !condition() {
        assert!(Instant::now() < until, "delivery did not progress");
        thread::sleep(Duration::from_millis(5));
    }
}
fn exercise_fee_outage(restart: bool) -> Result<()> {
    let root = tempfile::tempdir()?;
    let (config, inner, api) = setup(root.path(), false)?;
    let rpc = Arc::new(FeeOutage {
        inner: inner.clone(),
        failed: AtomicBool::new(true),
        failures: AtomicUsize::new(0),
    });
    let mut node = Daemon::new(
        config.clone(),
        Chain::new(rpc.clone(), &config.compiler),
        false,
    )?;
    node.worker = Arc::new(HttpWorker::with_transport(json!({}), api.clone())?);
    await_stake_readiness(&node)?;
    node.tick()?;
    wait(|| rpc.failures.load(Ordering::SeqCst) > 0);
    let first = node
        .store
        .collected_round(&inner.job_id.clone(), 0)?
        .context("durable API observation missing before fee request")?["observation"]
        .clone();
    assert!(node.store.get_report(&inner.job_id.clone(), 0)?.is_none());
    assert_eq!(api.calls.lock().unwrap().len(), 1);
    rpc.failed.store(false, Ordering::SeqCst);
    let mut restored = if restart {
        drop(node);
        Daemon::new(config.clone(), Chain::new(rpc, &config.compiler), false)?
    } else {
        node
    };
    restored.worker = Arc::new(HttpWorker::with_transport(json!({}), api.clone())?);
    restored.tick()?;
    wait(|| {
        restored
            .store
            .get_report(&inner.job_id.clone(), 0)
            .unwrap()
            .is_some_and(|r| r["status"] == "submitted")
    });
    assert_eq!(
        api.calls.lock().unwrap().len(),
        1,
        "restart must not collect another API value"
    );
    assert_eq!(
        restored
            .store
            .collected_round(&inner.job_id.clone(), 0)?
            .unwrap()["observation"],
        first
    );
    // Submitted is durably committed before network I/O; wait for that I/O
    // separately instead of racing the publication thread after the DB marker.
    wait(|| inner.submissions.lock().unwrap().len() == 1);
    assert_eq!(inner.submissions.lock().unwrap().len(), 1);
    Ok(())
}

#[test]
fn fee_outage_then_restart_reuses_durable_api_observation_without_recollection() -> Result<()> {
    exercise_fee_outage(true)
}
#[test]
fn fee_outage_retries_in_same_process_without_recollecting() -> Result<()> {
    exercise_fee_outage(false)
}

#[test]
fn recovered_observation_from_changed_job_origin_is_not_signed_or_sent() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (config, inner, api) = setup(root.path(), false)?;
    let rpc = Arc::new(FeeOutage {
        inner: inner.clone(),
        failed: AtomicBool::new(true),
        failures: AtomicUsize::new(0),
    });
    let mut node = Daemon::new(
        config.clone(),
        Chain::new(rpc.clone(), &config.compiler),
        false,
    )?;
    node.worker = Arc::new(HttpWorker::with_transport(json!({}), api.clone())?);
    await_stake_readiness(&node)?;
    node.tick()?;
    wait(|| rpc.failures.load(Ordering::SeqCst) > 0);
    assert!(
        node.store
            .collected_round(&inner.job_id.clone(), 0)?
            .is_some()
    );
    drop(node);
    // Synthetic accepted-origin change after a reorganization. The preserved
    // collection is intentionally still bound to its earlier acceptance anchor.
    let db = rusqlite::Connection::open(&config.database)?;
    db.execute(
        "UPDATE jobs SET discovered_anchor=? WHERE job_id=?",
        rusqlite::params![hash(99), inner.job_id.clone()],
    )?;
    drop(db);
    rpc.failed.store(false, Ordering::SeqCst);
    let node = Daemon::new(
        config.clone(),
        Chain::new(rpc.clone(), &config.compiler),
        false,
    )?;
    node.publication.pulse();
    wait(|| !node.publication.completed().is_empty());
    assert!(node.store.get_report(&inner.job_id.clone(), 0)?.is_none());
    assert!(inner.submissions.lock().unwrap().is_empty());
    assert_eq!(api.calls.lock().unwrap().len(), 1);
    assert!(
        node.store
            .collected_round(&inner.job_id.clone(), 0)?
            .is_some()
    );
    Ok(())
}
