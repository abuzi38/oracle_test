//! The real worker, executor, journal, signer, and native covenant VM receive a
//! single external pulse. Only the chain peer is synthetic.
use super::*;

// Native preparation/signing executes the real covenant VM. Its debug-build
// CPU time is not a scheduler deadline; this bound detects a hung test harness.
const NATIVE_VM_WATCHDOG: Duration = Duration::from_secs(60);

struct CountedPeer {
    node: Arc<Node>,
    calls: std::sync::atomic::AtomicUsize,
    submissions: Mutex<Vec<Instant>>,
    mempool_checks: Mutex<Vec<Instant>>,
}
impl Rpc for CountedPeer {
    fn call(&self, method: &str, request: &Value) -> Result<Value> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if method == "getMempoolEntry" {
            self.mempool_checks.lock().unwrap().push(Instant::now());
        }
        if method == "submitTransaction" {
            self.submissions.lock().unwrap().push(Instant::now());
        }
        self.node.call(method, request)
    }
}
fn wait_for(timeout: Duration, condition: impl Fn() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while !condition() {
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(5));
    }
    true
}
fn stop(worker: &mut FiftyWorker) {
    worker.cancel();
    assert!(
        wait_for(NATIVE_VM_WATCHDOG, || worker
            .handle
            .as_ref()
            .is_none_or(|h| h.is_finished())),
        "worker did not finish in-flight native VM work and cancel its scheduled wait within the harness watchdog"
    );
    assert!(worker.join_if_finished());
}
fn worker(e: &Executor, node: &Arc<Node>) -> Result<(FiftyWorker, Arc<CountedPeer>)> {
    // These worker scheduling tests begin with an API result already ready.
    // Collect it through the fixture's real HttpWorker/fake transport so the
    // independently constructed worker never touches a public HTTP endpoint.
    let row = e
        .store
        .fifty_jobs()?
        .into_iter()
        .next()
        .context("missing accepted job")?;
    let id = text(&row["job_id"])?;
    if e.store
        .fifty_observation(id, &e.identity.node_key)?
        .is_none()
    {
        let observation = e.http.collect_fifty(
            &row["record"]["manifest"],
            Some(now()),
            &Cancellation::default(),
        )?;
        e.store
            .save_fifty_observation(id, &e.identity.node_key, &observation)?;
    }
    let peer = Arc::new(CountedPeer {
        node: node.clone(),
        calls: std::sync::atomic::AtomicUsize::new(0),
        submissions: Mutex::new(vec![]),
        mempool_checks: Mutex::new(vec![]),
    });
    let mut config = e.config.clone();
    config.poll_seconds = 5;
    let chain = Chain::new(peer.clone(), &config.compiler);
    let worker = FiftyWorker::new(&config, &chain, false)?;
    worker.set_chain_healthy(true);
    Ok((worker, peer))
}

// Catches a preparation commit waiting for another scan before submission;
// also catches an internal follow-up loop continuing once progress has stopped.
#[test]
fn one_scan_pulse_prepares_and_submits_without_idle_rpc_polling() -> Result<()> {
    executor_profile_hooks(
        Some(|e, node, _| {
            let (mut worker, peer) = worker(e, node)?;
            thread::sleep(Duration::from_millis(30));
            assert_eq!(
                peer.calls.load(Ordering::SeqCst),
                0,
                "idle worker ran without a wake or deadline"
            );
            let started = Instant::now();
            worker.pulse();
            let submitted = wait_for(NATIVE_VM_WATCHDOG, || {
                !node.ledger.lock().unwrap().sent.is_empty()
            });
            let submission_elapsed = started.elapsed();
            let idle = submitted && wait_for(NATIVE_VM_WATCHDOG, || worker.idle());
            let calls = peer.calls.load(Ordering::SeqCst);
            thread::sleep(Duration::from_millis(100));
            let idle_calls = peer.calls.load(Ordering::SeqCst);
            stop(&mut worker);
            assert!(
                submitted,
                "one pulse did not advance native preparation to submission within the harness watchdog ({submission_elapsed:?})"
            );
            assert!(idle, "worker did not settle after durable progress stopped");
            assert_eq!(
                idle_calls, calls,
                "worker repeatedly called RPC with no due deadline"
            );
            assert_eq!(node.ledger.lock().unwrap().sent.len(), 1);
            Ok(())
        }),
        None,
    )
}

// Catches a failed/uncertain send sleeping until unrelated scanner activity,
// or a fixed rapid retry poll ignoring the existing per-intent retry deadline.
#[test]
fn pending_retry_wakes_at_its_cooldown_without_another_scan_pulse() -> Result<()> {
    executor_profile_with(Some(|e, node, _api, _genesis| {
        node.ledger.lock().unwrap().ambiguous = true;
        let (mut worker, peer) = worker(e, node)?;
        let started = Instant::now();
        worker.pulse();
        // Observe actual first-attempt completion before waiting for a retry.
        // Preparation and real VM signing can exceed the five-second cooldown
        // in debug builds, so neither phase is bounded by the old seven-second
        // end-to-end wait. The attempt timestamps below enforce the cooldown.
        let submitted = wait_for(NATIVE_VM_WATCHDOG, || {
            !node.ledger.lock().unwrap().sent.is_empty()
        });
        let submission_elapsed = started.elapsed();
        let retry_started = Instant::now();
        let retried = submitted
            && wait_for(NATIVE_VM_WATCHDOG, || {
                node.ledger.lock().unwrap().sent.len() >= 2
            });
        let retry_elapsed = retry_started.elapsed();
        stop(&mut worker);
        assert!(
            submitted,
            "first native submission did not finish within the harness watchdog ({submission_elapsed:?})"
        );
        assert!(
            retried,
            "pending retry did not complete without another scan pulse ({retry_elapsed:?} after first submission; first attempt {submission_elapsed:?})"
        );
        let times = peer.submissions.lock().unwrap();
        assert_eq!(times.len(), 2, "retry deadline created duplicate sends");
        let checks = peer.mempool_checks.lock().unwrap();
        assert_eq!(
            checks.len(),
            2,
            "retry deadline repeated pending validation"
        );
        // Retry admission reserves its window before input validation, and
        // refreshes it before the final live-input check. The first broadcast
        // can therefore occur later than that window's start. Measure from a
        // preceding observable attempt RPC, rather than broadcast-to-broadcast.
        assert!(
            checks[1].duration_since(checks[0]) >= Duration::from_secs(5),
            "pending retry started before its existing attempt window expired"
        );
        assert!(
            times[1] >= checks[1],
            "retry broadcast preceded its validation"
        );
        Ok(())
    }))
}

// Catches a permanently due job imposing a one-second scanner loop even while
// the independent worker owns preparation, retries, and collection completion.
#[test]
fn due_work_does_not_replace_the_scanner_safety_deadline_with_fixed_polling() -> Result<()> {
    executor_profile_hooks(
        Some(|e, node, _| {
            let chain = Chain::new(node.clone(), &e.config.compiler);
            let mut daemon = Daemon::new(e.config.clone(), chain, false)?;
            let delay = daemon.next_scan_delay()?;
            assert!(daemon.shutdown(Duration::from_secs(3)));
            assert_eq!(delay, Duration::from_secs(e.config.poll_seconds));
            Ok(())
        }),
        None,
    )
}
