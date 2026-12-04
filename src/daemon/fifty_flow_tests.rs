//! Accepted due jobs collect once before activation/finality; signing stays gated.
use super::*;
use std::sync::atomic::AtomicUsize;

struct ImmediateApi(Arc<AtomicUsize>);
impl Transport for ImmediateApi {
    fn fetch(&self, _: Request, _: Instant) -> std::result::Result<Response, FetchError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(Response {
            bytes: br#"{"price":123}"#.to_vec(),
            encoding: "identity".into(),
        })
    }
}
fn await_observation(e: &mut Executor, id: &str) -> Result<Value> {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        e.flush_collections()?;
        if let Some(value) = e.store.fifty_observation(id, &e.identity.node_key)? {
            return Ok(value);
        }
        ensure!(
            Instant::now() < deadline,
            "due accepted phase-zero job did not collect before activation"
        );
        thread::sleep(Duration::from_millis(2));
    }
}
fn job_id(e: &Executor) -> Result<String> {
    Ok(text(&e.store.fifty_jobs()?[0]["job_id"])?.to_owned())
}
#[test]
fn due_phase_zero_collects_before_chain_median_without_signing_and_freezes_once() -> Result<()> {
    executor_profile_hooks(
        Some(|e, node, query_at| {
            let count = Arc::new(AtomicUsize::new(0));
            e.http = HttpWorker::with_transport(json!({}), Arc::new(ImmediateApi(count.clone())))?;
            node.ledger.lock().unwrap().median = Some(query_at - 1);
            let id = job_id(e)?;
            e.step()?;
            let frozen = await_observation(e, &id)?;
            assert_eq!(count.load(Ordering::SeqCst), 1);
            assert!(e.store.fifty_transactions()?.is_empty());
            assert!(e.store.reserved_inputs()?.is_empty());
            for _ in 0..8 {
                e.step()?;
            }
            assert_eq!(
                e.store.fifty_observation(&id, &e.identity.node_key)?,
                Some(frozen.clone())
            );
            assert_eq!(
                count.load(Ordering::SeqCst),
                1,
                "frozen API observation was recollected"
            );
            node.ledger.lock().unwrap().median = Some(query_at + 1);
            e.step()?;
            assert_eq!(e.store.fifty_pending_transactions()?.len(), 1);
            assert_eq!(count.load(Ordering::SeqCst), 1);
            assert_eq!(
                e.store.fifty_observation(&id, &e.identity.node_key)?,
                Some(frozen.clone())
            );
            e.step()?;
            node.accept_last(1_000_011)?;
            scan(e)?;
            e.step()?;
            let pending = e.store.fifty_pending_transactions()?;
            assert_eq!(pending.len(), 1);
            assert!(pending[0]["payload"]["fifty_receipt_request"].is_object());
            assert_eq!(
                count.load(Ordering::SeqCst),
                1,
                "activation acceptance resampled frozen API data"
            );
            assert_eq!(
                e.store.fifty_observation(&id, &e.identity.node_key)?,
                Some(frozen)
            );
            Ok(())
        }),
        None,
    )
}
struct FailedChain;
impl Rpc for FailedChain {
    fn call(&self, _: &str, _: &Value) -> Result<Value> {
        anyhow::bail!("fixture readiness transport failed")
    }
}
#[test]
fn accepted_due_collection_does_not_wait_for_chain_rpc_recovery() -> Result<()> {
    executor_profile_hooks(
        Some(|e, _node, _| {
            let count = Arc::new(AtomicUsize::new(0));
            e.http = HttpWorker::with_transport(json!({}), Arc::new(ImmediateApi(count.clone())))?;
            e.chain.rpc = Arc::new(FailedChain);
            let id = job_id(e)?;
            let _ = e.step();
            await_observation(e, &id)?;
            assert_eq!(count.load(Ordering::SeqCst), 1);
            assert!(e.store.fifty_transactions()?.is_empty());
            Ok(())
        }),
        None,
    )
}
#[test]
fn frozen_phase_zero_observation_survives_restart_before_activation() -> Result<()> {
    executor_profile_hooks(
        Some(|e, node, query_at| {
            let count = Arc::new(AtomicUsize::new(0));
            e.http = HttpWorker::with_transport(json!({}), Arc::new(ImmediateApi(count.clone())))?;
            node.ledger.lock().unwrap().median = Some(query_at);
            let id = job_id(e)?;
            e.step()?;
            let frozen = await_observation(e, &id)?;
            let api = Arc::new(Api(Mutex::new(0)));
            *e = executor(&e.config, node.clone(), api.clone())?;
            e.step()?;
            assert_eq!(
                e.store.fifty_observation(&id, &e.identity.node_key)?,
                Some(frozen)
            );
            assert_eq!(*api.0.lock().unwrap(), 0);
            assert!(e.store.fifty_transactions()?.is_empty());
            Ok(())
        }),
        None,
    )
}
struct CancellableApi {
    started: Arc<AtomicUsize>,
    cancelled: Arc<AtomicBool>,
}
impl Transport for CancellableApi {
    fn fetch(&self, _: Request, _: Instant) -> std::result::Result<Response, FetchError> {
        unreachable!("cancellation-aware transport required")
    }
    fn fetch_cancellable(
        &self,
        _: Request,
        deadline: Instant,
        cancellation: &Cancellation,
    ) -> std::result::Result<Response, FetchError> {
        self.started.fetch_add(1, Ordering::SeqCst);
        while Instant::now() < deadline {
            if cancellation.is_cancelled() {
                self.cancelled.store(true, Ordering::SeqCst);
                return Err(FetchError("cancelled"));
            }
            thread::sleep(Duration::from_millis(1));
        }
        Err(FetchError("timeout"))
    }
}
#[test]
fn accepted_close_cancels_phase_zero_collection_and_discards_late_result() -> Result<()> {
    executor_profile_hooks(
        Some(|e, node, query_at| {
            let started = Arc::new(AtomicUsize::new(0));
            let cancelled = Arc::new(AtomicBool::new(false));
            e.http = HttpWorker::with_transport(
                json!({}),
                Arc::new(CancellableApi {
                    started: started.clone(),
                    cancelled: cancelled.clone(),
                }),
            )?;
            node.ledger.lock().unwrap().median = Some(query_at - 1);
            let id = job_id(e)?;
            e.step()?;
            let deadline = Instant::now() + Duration::from_secs(2);
            while started.load(Ordering::SeqCst) == 0 {
                ensure!(
                    Instant::now() < deadline,
                    "phase-zero API was never dispatched"
                );
                thread::sleep(Duration::from_millis(1));
            }
            let close = close_tests::close_transaction(e, node)?;
            close_tests::accept_close(node, &e.config, &close)?;
            let deadline = Instant::now() + Duration::from_secs(2);
            while e.collections_busy() {
                e.flush_collections()?;
                ensure!(
                    Instant::now() < deadline,
                    "closed phase-zero collection was not cancelled"
                );
                thread::sleep(Duration::from_millis(1));
            }
            assert!(cancelled.load(Ordering::SeqCst));
            assert!(
                e.store
                    .fifty_observation(&id, &e.identity.node_key)?
                    .is_none()
            );
            assert!(e.store.fifty_transactions()?.is_empty());
            assert!(node.ledger.lock().unwrap().sent.is_empty());
            Ok(())
        }),
        None,
    )
}

struct HeldApi {
    calls: Arc<AtomicUsize>,
    release: Arc<AtomicBool>,
}
impl Transport for HeldApi {
    fn fetch(&self, _: Request, _: Instant) -> std::result::Result<Response, FetchError> {
        unreachable!("cancellation-aware transport required")
    }
    fn fetch_cancellable(
        &self,
        _: Request,
        deadline: Instant,
        cancellation: &Cancellation,
    ) -> std::result::Result<Response, FetchError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        while !self.release.load(Ordering::SeqCst) {
            if cancellation.is_cancelled() {
                return Err(FetchError("cancelled"));
            }
            if Instant::now() >= deadline {
                return Err(FetchError("timeout"));
            }
            thread::sleep(Duration::from_millis(1));
        }
        Ok(Response {
            bytes: br#"{"price":123}"#.to_vec(),
            encoding: "identity".into(),
        })
    }
}
#[test]
fn phase_zero_does_not_prepare_or_reserve_until_api_result_is_frozen() -> Result<()> {
    executor_profile_hooks(
        Some(|e, _node, _| {
            let calls = Arc::new(AtomicUsize::new(0));
            let release = Arc::new(AtomicBool::new(false));
            e.http = HttpWorker::with_transport(
                json!({}),
                Arc::new(HeldApi {
                    calls: calls.clone(),
                    release: release.clone(),
                }),
            )?;
            let id = job_id(e)?;
            let outcome = e.step();
            // Always release the test transport before asserting, including RED.
            let prepared = e.store.fifty_transactions()?;
            let reserved = e.store.reserved_inputs()?;
            release.store(true, Ordering::SeqCst);
            outcome?;
            assert!(
                prepared.is_empty(),
                "activation signed before valid API results were frozen"
            );
            assert!(
                reserved.is_empty(),
                "activation reserved funds while APIs were still running"
            );
            await_observation(e, &id)?;
            e.step()?;
            assert_eq!(e.store.fifty_pending_transactions()?.len(), 1);
            assert_eq!(calls.load(Ordering::SeqCst), 1);
            Ok(())
        }),
        None,
    )
}
struct UnusableApi(Arc<AtomicUsize>);
impl Transport for UnusableApi {
    fn fetch(&self, _: Request, _: Instant) -> std::result::Result<Response, FetchError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Err(FetchError("http_status"))
    }
}
#[test]
fn phase_zero_all_failed_sources_reject_without_activation_fees_or_recollection() -> Result<()> {
    executor_profile_hooks(
        Some(|e, node, _| {
            let calls = Arc::new(AtomicUsize::new(0));
            e.http = HttpWorker::with_transport(json!({}), Arc::new(UnusableApi(calls.clone())))?;
            let id = job_id(e)?;
            e.step()?;
            let deadline = Instant::now() + Duration::from_secs(2);
            while e
                .store
                .fifty_job_rejection(&id, &e.identity.node_key)?
                .is_none()
            {
                e.flush_collections()?;
                ensure!(
                    Instant::now() < deadline,
                    "unusable source result not rejected"
                );
                thread::sleep(Duration::from_millis(2));
            }
            assert!(
                e.store.fifty_transactions()?.is_empty(),
                "activation funded an unusable all-failed job"
            );
            assert!(e.store.reserved_inputs()?.is_empty());
            let attempts = calls.load(Ordering::SeqCst);
            assert!(attempts > 0);
            for _ in 0..8 {
                e.step()?;
            }
            assert_eq!(calls.load(Ordering::SeqCst), attempts);
            let api = Arc::new(Api(Mutex::new(0)));
            *e = executor(&e.config, node.clone(), api.clone())?;
            e.step()?;
            assert_eq!(*api.0.lock().unwrap(), 0);
            assert!(e.store.fifty_transactions()?.is_empty());
            Ok(())
        }),
        None,
    )
}

#[test]
fn existing_unchanged_intent_does_not_report_preparation_progress() -> Result<()> {
    executor_profile_with(Some(|e, node, _api, _| {
        let prepared = e.store.fifty_pending_transactions()?[0].clone();
        let id = text(&prepared["txid"])?;
        // A retained confirmation can outlive a captured mutable job head. A
        // duplicate commit is no progress, regardless of why that view lags.
        e.store.mark_wallet_transaction(id, "submitted")?;
        e.store.mark_wallet_transaction(id, "confirmed")?;
        let before = e.store.fifty_transactions()?;
        let progressed = e.step()?;
        assert_eq!(e.store.fifty_transactions()?, before);
        assert!(
            !progressed,
            "unchanged financial journal caused another immediate worker turn"
        );
        assert!(node.ledger.lock().unwrap().sent.is_empty());
        Ok(())
    }))
}
