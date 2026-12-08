//! Independent atomic-profile executor. The accepted scanner owns head changes;
//! this worker owns API collection, signer requests, durable intents and sends.
use super::*;
use crate::fifty::{
    ActivationRequest, AdmissionRequest, ChainCell, FundingInput, ReceiptRequest, STAKE,
    TOKEN_ACTOR,
};
use argent_runtime::ArtifactValue;
use kaspa_consensus_core::tx::TransactionOutpoint;
use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
/// A queued wake is acknowledged before work starts, so new work cannot be lost.
#[derive(Clone)]
pub(super) struct Wake {
    sender: mpsc::SyncSender<()>,
    pending: Arc<AtomicBool>,
    processing: Arc<AtomicBool>,
}
impl Wake {
    fn new(sender: mpsc::SyncSender<()>) -> Self {
        Self {
            sender,
            pending: Arc::new(AtomicBool::new(false)),
            processing: Arc::new(AtomicBool::new(false)),
        }
    }
    pub(super) fn pulse(&self) {
        if !self.pending.swap(true, Ordering::AcqRel) {
            match self.sender.try_send(()) {
                Ok(()) | Err(mpsc::TrySendError::Full(())) => {}
                Err(mpsc::TrySendError::Disconnected(())) => {
                    self.pending.store(false, Ordering::Release);
                }
            }
        }
    }
    fn begin(&self) {
        self.processing.store(true, Ordering::Release);
        self.pending.store(false, Ordering::Release);
    }
    fn finish(&self) {
        self.processing.store(false, Ordering::Release);
    }
    fn idle(&self) -> bool {
        !self.pending.load(Ordering::Acquire) && !self.processing.load(Ordering::Acquire)
    }
}
pub(super) struct FiftyWorker {
    diagnostics: crate::operations::diagnostics::DiagnosticsHandle,
    wake: Wake,
    collecting: Arc<AtomicBool>,
    chain_healthy: Arc<AtomicBool>,
    cancellation: Cancellation,
    cancellations: Arc<Mutex<BTreeMap<String, Cancellation>>>,
    handle: Option<JoinHandle<()>>,
}
impl FiftyWorker {
    pub fn new(config: &Config, chain: &Chain, observe: bool) -> Result<Self> {
        let diagnostics = crate::operations::diagnostics::DiagnosticsHandle::new();
        let worker_diagnostics = diagnostics.clone();
        let (sender, receiver) = mpsc::sync_channel(1);
        let cancellation = Cancellation::default();
        let cancellations = Arc::new(Mutex::new(BTreeMap::new()));
        let collection_cancellations = cancellations.clone();
        let token = cancellation.clone();
        let wake = Wake::new(sender);
        let worker_wake = wake.clone();
        let collecting = Arc::new(AtomicBool::new(false));
        let active_collections = collecting.clone();
        let chain_healthy = Arc::new(AtomicBool::new(false));
        let healthy = chain_healthy.clone();
        let handle = if observe
            || !config.wallet.is_file()
            || config.fifty.as_ref().is_some_and(|v| v["enabled"] == false)
        {
            None
        } else {
            let config = config.clone();
            let chain =
                Chain::with_limits(chain.rpc.clone(), &config.compiler, config.scan.clone())?;
            // Fallible resources must be ready before startup can report an
            // enabled worker. A transient failure returns to the caller instead
            // of leaving a successfully constructed handle to a dead thread.
            let mut collections = executor::collection::Collections::new(config.workers);
            collections.set_wake(worker_wake.clone());
            collections.set_cancellations(collection_cancellations);
            let mut worker = Executor {
                diagnostics: worker_diagnostics,
                collections,
                chain_healthy: healthy,
                store: Store::open(&config.database, config.storage.clone())?,
                wallet: Wallet::new(&config.wallet),
                identity: WalletState::new(&Wallet::new(&config.wallet))?,
                http: HttpWorker::with_limits(config.credentials.clone(), config.http.clone())?,
                config,
                chain,
                token: token.clone(),
                after: None,
                attempting: None,
                pending_after: None,
                cooldown: BTreeMap::new(),
            };
            Some(
                thread::Builder::new()
                    .name("oracle-fifty".into())
                    .spawn(move || {
                        let mut retry_after = Instant::now();
                        let mut immediate = false;
                        while !token.is_cancelled() {
                            if !immediate {
                                let commit_retry = worker.collections_commit_pending();
                                if commit_retry {
                                    // Preserve the existing failed-commit backoff even
                                    // when fresh scan pulses are arriving frequently.
                                    thread::sleep(retry_after.saturating_duration_since(Instant::now()));
                                }
                                let deadline = match (worker.next_retry_deadline(), commit_retry) {
                                    (Some(deadline), true) => Some(deadline.min(retry_after)),
                                    (None, true) => Some(retry_after),
                                    (deadline, false) => deadline,
                                };
                                let message = match deadline {
                                    Some(deadline) => receiver.recv_timeout(deadline.saturating_duration_since(Instant::now())),
                                    None => receiver.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected),
                                };
                                match message {
                                    Ok(()) => worker_wake.begin(),
                                    Err(mpsc::RecvTimeoutError::Timeout) => {
                                        // A timer consumed no pulse. A concurrently
                                        // queued notification must remain pending.
                                        worker_wake.processing.store(true, Ordering::Release);
                                    }
                                    Err(_) => break,
                                }
                            }
                            if token.is_cancelled() {
                                break;
                            }
                            immediate = match worker.step() {
                                Ok(progress) => progress,
                                Err(error) => {
                                    if let Some(quote) = error.downcast_ref::<crate::wallet::FeeCeilingExceeded>() {
                                        // This typed error carries only public sompi amounts.
                                        crate::logging::event(&format!(
                                            "fifty_fee_ceiling_exceeded required_fee_sompi={} max_fee_sompi={}",
                                            quote.required, quote.ceiling
                                        ));
                                    } else {
                                        // Never expose arbitrary API bodies or sensitive input hints.
                                        crate::logging::event("fifty_executor_deferred");
                                    }
                                    false
                                }
                            };
                            worker.diagnostics.serviced(crate::operations::diagnostics::LaneId::Executor, Instant::now());
                            active_collections.store(worker.collections_busy(), Ordering::Release);
                            if worker.collections_commit_pending() {
                                retry_after = Instant::now() + Duration::from_millis(100);
                            }
                            // Durable progress is its own continuation. Keep the
                            // processing flag until that work settles; do not
                            // acknowledge or erase an external pulse on this path.
                            if !immediate {
                                worker_wake.finish();
                            }
                        }
                        worker_wake.finish();
                    })?,
            )
        };
        Ok(Self {
            diagnostics,
            wake,
            collecting,
            chain_healthy,
            cancellation,
            cancellations,
            handle,
        })
    }
    pub(super) fn diagnostics(&self) -> &crate::operations::diagnostics::DiagnosticsHandle {
        &self.diagnostics
    }
    pub(super) fn alive(&self) -> Option<bool> {
        self.handle.as_ref().map(|handle| !handle.is_finished())
    }
    pub fn set_chain_healthy(&self, healthy: bool) {
        self.chain_healthy.store(healthy, Ordering::Release);
    }
    pub fn pulse(&self) {
        if self.handle.is_some() {
            self.wake.pulse();
        }
    }
    pub fn cancel_inactive_collections(&self, store: &Store) -> Result<()> {
        let active = self
            .cancellations
            .lock()
            .map_err(|_| anyhow::anyhow!("collection cancellation registry unavailable"))?
            .iter()
            .map(|(id, token)| (id.clone(), token.clone()))
            .collect::<Vec<_>>();
        for (id, token) in active {
            if matches!(store.fifty_job_execution_state(&id)?, "closed" | "missing") {
                token.cancel();
            }
        }
        Ok(())
    }
    pub fn enabled(&self) -> bool {
        self.handle.is_some()
    }
    pub fn idle(&self) -> bool {
        self.wake.idle() && !self.collecting.load(Ordering::Acquire)
    }
    pub fn cancel(&self) {
        self.cancellation.cancel();
        self.wake.pulse();
    }
    pub fn join_if_finished(&mut self) -> bool {
        if self.handle.as_ref().is_some_and(|h| h.is_finished())
            && let Some(h) = self.handle.take()
        {
            let _ = h.join();
        }
        self.handle.is_none()
    }
}
impl Drop for FiftyWorker {
    fn drop(&mut self) {
        self.cancel();
    }
}
use executor::Executor;
mod executor;
