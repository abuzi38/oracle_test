//! Scheduler integration regressions with bounded deterministic network gates.
use super::*;
use std::sync::{
    Condvar,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
struct Gate {
    entered: AtomicBool,
    released: Mutex<bool>,
    signal: Condvar,
}
impl Gate {
    fn new() -> Self {
        Self {
            entered: AtomicBool::new(false),
            released: Mutex::new(false),
            signal: Condvar::new(),
        }
    }
    fn wait(&self, deadline: Instant) {
        self.entered.store(true, Ordering::Release);
        let mut guard = self.released.lock().unwrap();
        while !*guard && Instant::now() < deadline {
            guard = self
                .signal
                .wait_timeout(guard, Duration::from_millis(5))
                .unwrap()
                .0;
        }
    }
    fn release(&self) {
        *self.released.lock().unwrap() = true;
        self.signal.notify_all();
    }
    fn wait_entered(&self) {
        until(|| self.entered.load(Ordering::Acquire));
    }
}
struct GatedApi {
    gate: Arc<Gate>,
    calls: AtomicUsize,
    fail: bool,
}
impl Transport for GatedApi {
    fn fetch(&self, _: Request, deadline: Instant) -> std::result::Result<Response, FetchError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.gate.wait(deadline);
        if self.fail {
            Err(FetchError("http_status"))
        } else {
            Ok(Response {
                bytes: br#"{"price":"123.45"}"#.to_vec(),
                encoding: "identity".into(),
            })
        }
    }
}
struct GatedRpc {
    inner: Arc<ConsensusFixture>,
    submit: Arc<Gate>,
    scans: AtomicUsize,
}
impl Rpc for GatedRpc {
    fn call(&self, method: &str, params: &Value) -> Result<Value> {
        if method == "getVirtualChainFromBlock" {
            self.scans.fetch_add(1, Ordering::SeqCst);
        }
        if method == "submitTransaction" {
            self.submit.wait(Instant::now() + Duration::from_secs(5));
        }
        self.inner.call(method, params)
    }
}
fn until(mut check: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(5);
    while !check() {
        assert!(Instant::now() < end, "worker outcome did not arrive");
        thread::sleep(Duration::from_millis(2));
    }
}
#[test]
fn fair_failed_rounds_are_attempted_once_without_starving_other_jobs() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (mut config, rpc, _) = setup(root.path(), false)?;
    config.workers = 1;
    let chain = Chain::new(rpc, &config.compiler);
    let mut node = Daemon::new(config, chain, false)?;
    node.discover(now())?;
    let original = node.store.jobs()?.pop().context("original job")?;
    for n in [21, 22] {
        let mut manifest = original["manifest"].clone();
        manifest["nonce"] = json!(hash(n));
        manifest["name"] = json!(format!("Fair job {n}"));
        manifest["sources"][0]["url"] = json!(format!("https://api.example.com/{n}"));
        node.store
            .save_job(&hash(n), &manifest, &hash(n), Some(&hash(4)))?;
    }
    let gate = Arc::new(Gate::new());
    gate.release();
    let api = Arc::new(GatedApi {
        gate,
        calls: AtomicUsize::new(0),
        fail: true,
    });
    node.worker = Arc::new(HttpWorker::with_transport(json!({}), api.clone())?);
    let end = Instant::now() + Duration::from_secs(3);
    while api.calls.load(Ordering::SeqCst) < 3 {
        ensure!(Instant::now() < end, "later jobs starved");
        node.tick()?;
        assert!(node.collections.len() <= 1);
        thread::sleep(Duration::from_millis(2));
    }
    for _ in 0..5 {
        node.tick()?;
        thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(
        api.calls.load(Ordering::SeqCst),
        3,
        "a failed round must not recollect every tick"
    );
    assert_eq!(node.attempted.len(), 3);
    Ok(())
}
#[test]
fn slow_api_does_not_stop_discovery_or_duplicate_round_work() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (mut config, inner, _) = setup(root.path(), false)?;
    config.workers = 2;
    let submit = Arc::new(Gate::new());
    submit.release();
    let rpc = Arc::new(GatedRpc {
        inner,
        submit,
        scans: AtomicUsize::new(0),
    });
    let chain = Chain::new(rpc.clone(), &config.compiler);
    let mut node = Daemon::new(config, chain, false)?;
    let gate = Arc::new(Gate::new());
    let api = Arc::new(GatedApi {
        gate: gate.clone(),
        calls: AtomicUsize::new(0),
        fail: true,
    });
    node.worker = Arc::new(HttpWorker::with_transport(json!({}), api.clone())?);
    await_stake_readiness(&node)?;
    node.tick()?;
    gate.wait_entered();
    let scans = rpc.scans.load(Ordering::SeqCst);
    let start = Instant::now();
    node.tick()?;
    assert!(
        start.elapsed() < Duration::from_millis(500),
        "discovery waited for HTTPS"
    );
    assert!(rpc.scans.load(Ordering::SeqCst) > scans);
    assert_eq!(api.calls.load(Ordering::SeqCst), 1);
    gate.release();
    assert!(node.shutdown(Duration::from_secs(5)));
    Ok(())
}
#[test]
fn slow_submit_runs_off_discovery_with_durable_signed_reservations() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (config, inner, api) = setup(root.path(), false)?;
    let submit = Arc::new(Gate::new());
    let rpc = Arc::new(GatedRpc {
        inner: inner.clone(),
        submit: submit.clone(),
        scans: AtomicUsize::new(0),
    });
    let chain = Chain::new(rpc.clone(), &config.compiler);
    let mut node = Daemon::new(config, chain, false)?;
    node.worker = Arc::new(HttpWorker::with_transport(json!({}), api.clone())?);
    await_stake_readiness(&node)?;
    node.tick()?;
    submit.wait_entered();
    let scans = rpc.scans.load(Ordering::SeqCst);
    let start = Instant::now();
    node.tick()?;
    assert!(
        start.elapsed() < Duration::from_millis(500),
        "discovery waited for submit RPC"
    );
    assert!(rpc.scans.load(Ordering::SeqCst) > scans);
    let report = node
        .store
        .get_report(&job_id(&node), 0)?
        .context("persisted report")?;
    assert_eq!(report["status"], "submitted");
    assert_eq!(node.store.reserved_inputs()?.len(), 3);
    assert_eq!(api.calls.lock().unwrap().len(), 1);
    submit.release();
    until(|| inner.submit_attempts.load(Ordering::SeqCst) > 0);
    assert!(node.shutdown(Duration::from_secs(5)));
    Ok(())
}
#[test]
fn shutdown_is_bounded_and_cancels_slow_collection_before_signing() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (config, rpc, _) = setup(root.path(), false)?;
    let mut node = Daemon::new(
        config.clone(),
        Chain::new(rpc.clone(), &config.compiler),
        false,
    )?;
    let gate = Arc::new(Gate::new());
    let api = Arc::new(GatedApi {
        gate: gate.clone(),
        calls: AtomicUsize::new(0),
        fail: false,
    });
    node.worker = Arc::new(HttpWorker::with_transport(json!({}), api)?);
    await_stake_readiness(&node)?;
    node.tick()?;
    gate.wait_entered();
    let start = Instant::now();
    assert!(!node.shutdown(Duration::from_millis(40)));
    assert!(start.elapsed() < Duration::from_millis(250));
    gate.release();
    until(|| {
        node.collections
            .values()
            .all(|c| c.handle.as_ref().is_none_or(|h| h.is_finished()))
    });
    assert!(node.store.get_report(&job_id(&node), 0)?.is_none());
    assert_eq!(rpc.submit_attempts.load(Ordering::SeqCst), 0);
    Ok(())
}
#[test]
fn cold_once_settles_initial_stake_readiness_and_publishes_without_second_tick() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (config, rpc, api) = setup(root.path(), false)?;
    let mut node = Daemon::new(
        config.clone(),
        Chain::new(rpc.clone(), &config.compiler),
        false,
    )?;
    node.worker = Arc::new(HttpWorker::with_transport(json!({}), api.clone())?);
    node.tick()?;
    node.settle_ready_work(Duration::from_secs(3))?;
    assert!(node.shutdown(Duration::from_secs(3)));
    assert_eq!(api.calls.lock().unwrap().len(), 1);
    assert!(rpc.submit_attempts.load(Ordering::SeqCst) >= 1);
    assert_eq!(
        node.store
            .get_report(&job_id(&node), 0)?
            .context("published report")?["status"],
        "submitted"
    );
    Ok(())
}
#[test]
fn expired_work_is_rejected_before_entering_publication_queue() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (config, rpc, api) = setup(root.path(), false)?;
    let mut node = daemon(config, rpc.clone(), api)?;
    node.discover(now())?;
    let mut record = node.store.jobs()?.pop().context("job")?;
    record["manifest"]["time"]["start"] = json!(now() - 120);
    record["manifest"]["time"]["end"] = json!(now() - 60);
    let task = PublicationTask {
        key: (job_id(&node), 0),
        record,
        value: json!({}),
        cancellation: Cancellation::default(),
    };
    assert!(node.publication.sender().prepare(task).is_err());
    assert_eq!(rpc.submit_attempts.load(Ordering::SeqCst), 0);
    Ok(())
}
struct RoundApi {
    calls: Mutex<Vec<(String, u64)>>,
}
impl Transport for RoundApi {
    fn fetch(&self, r: Request, _: Instant) -> std::result::Result<Response, FetchError> {
        self.calls
            .lock()
            .unwrap()
            .push((r.url.path().into(), now()));
        Err(FetchError("http_status"))
    }
}
#[test]
fn future_one_shot_runs_between_long_scan_polls_without_duplicates() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (mut config, inner, _) = setup(root.path(), false)?;
    config.poll_seconds = 5;
    let submit = Arc::new(Gate::new());
    submit.release();
    let rpc = Arc::new(GatedRpc {
        inner,
        submit,
        scans: AtomicUsize::new(0),
    });
    let chain = Chain::new(rpc.clone(), &config.compiler);
    let mut node = Daemon::new(config, chain, false)?;
    await_stake_readiness(&node)?;
    assert_eq!(node.next_scan_delay()?, Duration::from_secs(5));
    node.discover(now())?;
    let original = node.store.jobs()?.pop().context("job")?;
    let mut manifest = original["manifest"].clone();
    let start = now() + 1;
    manifest["time"] =
        json!({"start":start,"end":start+300,"step":300,"window":300,"deadline":300});
    manifest["nonce"] = json!(hash(21));
    manifest["sources"][0]["url"] = json!("https://api.example.com/short");
    node.store
        .save_job(&hash(21), &manifest, &hash(21), Some(&hash(4)))?;
    assert!(node.next_scan_delay()? <= Duration::from_secs(1));
    let scans = rpc.scans.load(Ordering::SeqCst);
    let api = Arc::new(RoundApi {
        calls: Mutex::new(vec![]),
    });
    node.worker = Arc::new(HttpWorker::with_transport(json!({}), api.clone())?);
    let end = Instant::now() + Duration::from_secs(5);
    while now() < start + 2 {
        ensure!(Instant::now() < end, "clock stopped");
        node.service_ready()?;
        thread::sleep(Duration::from_millis(10));
    }
    node.service_ready()?;
    assert_eq!(
        rpc.scans.load(Ordering::SeqCst),
        scans,
        "service_ready must not run consensus RPC"
    );
    let calls = api.calls.lock().unwrap();
    let rounds: Vec<_> = calls
        .iter()
        .filter(|(path, _)| path == "/short")
        .map(|(_, at)| *at)
        .collect();
    assert_eq!(
        rounds.len(),
        1,
        "one-shot query was missed or collected twice between scans"
    );
    let distinct: std::collections::BTreeSet<_> = rounds.iter().collect();
    assert_eq!(distinct.len(), rounds.len(), "a round was collected twice");
    Ok(())
}
#[test]
fn canonical_stake_answer_uses_live_proof_without_round_snapshot() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (config, rpc, api) = setup(root.path(), false)?;
    let mut node = daemon(config.clone(), rpc.clone(), api.clone())?;
    node.discover(now())?;
    let id = job_id(&node);
    let db = rusqlite::Connection::open(&config.database)?;
    db.execute("UPDATE jobs SET round_snapshots='{}' WHERE job_id=?", [&id])?;
    node.service_ready()?;
    until(|| rpc.submit_attempts.load(Ordering::SeqCst) > 0);
    assert_eq!(api.calls.lock().unwrap().len(), 1);
    let report = node
        .store
        .get_report(&id, 0)?
        .context("stake-backed publication missing")?;
    assert_eq!(report["payload"]["envelope"]["stake"]["origin_daa"], 90);
    assert_eq!(
        report["payload"]["envelope"]["answer"]["job"],
        serde_json::to_value(hex::decode(id)?)?
    );
    assert!(node.shutdown(Duration::from_secs(5)));
    Ok(())
}
#[test]
fn outbox_pulses_rotate_one_item_at_a_time_instead_of_restarting_at_first() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (config, rpc, api) = setup(root.path(), false)?;
    let mut node = daemon(config, rpc, api)?;
    node.discover(now())?;
    let original = node.store.jobs()?.pop().context("job")?;
    for n in [21, 22, 23] {
        let mut manifest = original["manifest"].clone();
        manifest["nonce"] = json!(hash(n));
        node.store
            .save_job(&hash(n), &manifest, &hash(n), Some(&hash(4)))?;
        node.store
            .prepare_report(&hash(n), 0, &json!({"txid":hash(n+10),"inputs":[]}))?;
    }
    let token = Cancellation::default();
    let publication = super::super::reconcile::Publication {
        repair_wallet: None,
        store: &node.store,
        chain: &node.chain,
        broadcast_allowed: false,
        fee_ceiling: node.config.max_fee_sompi,
        cancellation: &token,
    };
    let mut after = None;
    let mut visited = vec![];
    for _ in 0..4 {
        publication.reconcile_next(now(), &mut after)?;
        visited.push(after.clone().unwrap());
    }
    assert_ne!(visited[0], visited[1]);
    assert_ne!(visited[1], visited[2]);
    assert_eq!(visited[0], visited[3]);
    assert_eq!(node.store.pending_reports()?.len(), 3);
    Ok(())
}
struct TransientValidationRpc {
    inner: Arc<ConsensusFixture>,
    fail: AtomicBool,
    malformed: bool,
}
impl Rpc for TransientValidationRpc {
    fn call(&self, method: &str, params: &Value) -> Result<Value> {
        if method == "getUtxosByAddresses" && self.fail.swap(false, Ordering::SeqCst) {
            if self.malformed {
                return Ok(json!({"entries":"incomplete rpc body"}));
            }
            anyhow::bail!("temporary fixture consensus outage");
        }
        self.inner.call(method, params)
    }
}
#[test]
fn transient_job_validation_keeps_the_whole_scan_cursor_for_retry() -> Result<()> {
    for malformed in [false, true] {
        let root = tempfile::tempdir()?;
        let (config, inner, _) = setup(root.path(), false)?;
        let rpc = Arc::new(TransientValidationRpc {
            inner,
            fail: AtomicBool::new(true),
            malformed,
        });
        let mut node = Daemon::new(config.clone(), Chain::new(rpc, &config.compiler), false)?;
        let before = node.store.get_cursor()?;
        let error = node.discover(now()).unwrap_err();
        assert!(
            error
                .downcast_ref::<crate::chain::RetryableJobValidation>()
                .is_some()
        );
        assert_eq!(node.store.get_cursor()?, before);
        assert!(node.store.jobs()?.is_empty());
        assert!(node.store.wallet_cells()?.is_empty());
        assert_eq!(node.discover(now())?, 1);
        assert_eq!(node.store.get_cursor()?.as_deref(), Some(hash(5).as_str()));
        assert_eq!(node.store.jobs()?.len(), 1);
    }
    Ok(())
}
#[test]
fn lowered_fee_ceiling_retains_frozen_operator_intent_without_resending() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (mut config, rpc, api) = setup(root.path(), false)?;
    let mut node = daemon(config.clone(), rpc.clone(), api.clone())?;
    let prepared = collect_and_freeze(&mut node)?;
    crate::wallet::operator::validate_prepared(&prepared)?;
    let fee = uint(&prepared["fee_sompi"])?;
    ensure!(fee > 1, "fixture fee required");
    drop(node);
    let db = rusqlite::Connection::open(&config.database)?;
    db.execute("DELETE FROM reports", [])?;
    drop(db);
    config.max_fee_sompi = fee - 1;
    let mut restored = daemon(config, rpc.clone(), api)?;
    restored
        .store
        .save_wallet_transaction(&prepared, "submitted")?;
    restored.reconcile(now())?;
    restored.tick()?;
    // The synthetic removed report leaves a durable observation blocked by the
    // frozen operator inputs. Shutdown cancels that deferred work within grace;
    // draining it is deliberately not a prerequisite for preserving the intent.
    let shutdown_started = Instant::now();
    let _ = restored.shutdown(Duration::from_millis(100));
    assert!(shutdown_started.elapsed() < Duration::from_secs(1));
    let saved = restored.store.wallet_transactions(None)?;
    assert_eq!(saved[0]["status"], "submitted");
    assert_eq!(saved[0]["payload"], prepared);
    assert_eq!(restored.store.reserved_inputs()?.len(), 3);
    assert_eq!(rpc.submit_attempts.load(Ordering::SeqCst), 0);
    Ok(())
}
struct FailedScanRpc {
    inner: Arc<ConsensusFixture>,
    failed: AtomicBool,
}
impl Rpc for FailedScanRpc {
    fn call(&self, method: &str, params: &Value) -> Result<Value> {
        if method == "getVirtualChainFromBlock" && self.failed.load(Ordering::SeqCst) {
            anyhow::bail!("fixture scan unavailable");
        }
        self.inner.call(method, params)
    }
}
#[test]
fn scan_failure_pauses_new_collections_until_discovery_recovers() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (config, inner, api) = setup(root.path(), false)?;
    let rpc = Arc::new(FailedScanRpc {
        inner,
        failed: AtomicBool::new(false),
    });
    let mut node = Daemon::new(
        config.clone(),
        Chain::new(rpc.clone(), &config.compiler),
        false,
    )?;
    node.worker = Arc::new(HttpWorker::with_transport(json!({}), api.clone())?);
    node.discover(now())?;
    rpc.failed.store(true, Ordering::SeqCst);
    assert!(node.discover(now()).is_err());
    node.service_ready()?;
    thread::sleep(Duration::from_millis(20));
    assert!(api.calls.lock().unwrap().is_empty());
    assert!(node.collections.is_empty());
    rpc.failed.store(false, Ordering::SeqCst);
    node.discover(now())?;
    await_stake_readiness(&node)?;
    node.service_ready()?;
    until(|| !api.calls.lock().unwrap().is_empty());
    assert!(node.shutdown(Duration::from_secs(5)));
    Ok(())
}
#[test]
fn unaddressable_worker_queue_is_an_error_instead_of_allocation_panic() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (mut config, rpc, _) = setup(root.path(), false)?;
    config.workers = usize::MAX - 1;
    let chain = Chain::new(rpc, &config.compiler);
    assert!(Daemon::new(config, chain, false).is_err());
    Ok(())
}

struct ReacceptedJobRpc {
    inner: Arc<ConsensusFixture>,
    phase: AtomicUsize,
}
impl Rpc for ReacceptedJobRpc {
    fn call(&self, method: &str, params: &Value) -> Result<Value> {
        let phase = self.phase.load(Ordering::SeqCst);
        if phase > 0 && method == "getVirtualChainFromBlock" {
            let (parent, anchor, ids) = if phase == 1 {
                (hash(3), hash(7), vec![])
            } else {
                (hash(7), hash(8), vec![self.inner.job_id.clone()])
            };
            if params["startHash"] == parent {
                return Ok(
                    json!({"removedChainBlockHashes":[],"addedChainBlockHashes":[anchor],"acceptedTransactionIds":[{"acceptingBlockHash":anchor,"acceptedTransactionIds":ids}]}),
                );
            }
            ensure!(
                params["startHash"] == anchor,
                "unexpected reacceptance cursor"
            );
            return Ok(
                json!({"removedChainBlockHashes":[],"addedChainBlockHashes":[],"acceptedTransactionIds":[]}),
            );
        }
        if method == "getBlock" {
            if params["hash"] == hash(7) {
                return Ok(json!({"block":header(7,3,now()*1000,7,vec![])}));
            }
            if params["hash"] == hash(8) {
                let tx = self.inner.blocks[&hash(4)]["transactions"][0].clone();
                return Ok(json!({"block":header(8,7,now()*1000,8,vec![tx])}));
            }
        }
        self.inner.call(method, params)
    }
}

#[test]
fn reorg_quarantined_job_waits_for_reaccepted_origin_before_api_collection() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (config, inner, _) = setup(root.path(), false)?;
    // Establish the retained ancestor through the actual scan transaction.
    let baseline = Store::open(&config.database, config.storage.clone())?;
    baseline.apply_scan(&json!({"cursor":hash(3),"scan_anchors":[hash(3)]}))?;
    drop(baseline);
    let rpc = Arc::new(ReacceptedJobRpc {
        inner: inner.clone(),
        phase: AtomicUsize::new(0),
    });
    let mut node = Daemon::new(
        config.clone(),
        Chain::new(rpc.clone(), &config.compiler),
        false,
    )?;
    let gate = Arc::new(Gate::new());
    gate.release();
    let api = Arc::new(GatedApi {
        gate,
        calls: AtomicUsize::new(0),
        fail: true,
    });
    node.worker = Arc::new(HttpWorker::with_transport(json!({}), api.clone())?);
    await_stake_readiness(&node)?;
    assert_eq!(node.discover(now())?, 1);
    assert_eq!(node.store.jobs()?[0]["discovered_anchor"], hash(4));
    let snapshot = node.store.recovery_snapshot()?;
    node.store.recover_reorg_verified(
        &hash(5),
        &[hash(5), hash(4)],
        &hash(3),
        &snapshot,
        &[],
        &[],
    )?;
    assert!(node.store.jobs()?[0]["discovered_anchor"].is_null());
    rpc.phase.store(1, Ordering::SeqCst);
    node.tick()?;
    assert!(node.discovery_healthy, "replacement scan must succeed");
    assert_eq!(node.store.get_cursor()?, Some(hash(7)));
    assert!(node.collections.is_empty());
    assert!(node.attempted.is_empty());
    assert_eq!(api.calls.load(Ordering::SeqCst), 0);
    rpc.phase.store(2, Ordering::SeqCst);
    node.tick()?;
    until(|| api.calls.load(Ordering::SeqCst) == 1);
    assert_eq!(node.store.jobs()?[0]["discovered_anchor"], hash(8));
    node.tick()?;
    assert_eq!(api.calls.load(Ordering::SeqCst), 1);
    assert_eq!(inner.submit_attempts.load(Ordering::SeqCst), 0);
    assert!(node.shutdown(Duration::from_secs(5)));
    Ok(())
}
