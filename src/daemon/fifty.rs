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
    atomic::{AtomicBool, Ordering},
    mpsc,
};
pub(super) struct FiftyWorker {
    sender: mpsc::SyncSender<()>,
    pending: Arc<AtomicBool>,
    collecting: Arc<AtomicBool>,
    chain_healthy: Arc<AtomicBool>,
    cancellation: Cancellation,
    handle: Option<JoinHandle<()>>,
}
impl FiftyWorker {
    pub fn new(config: &Config, chain: &Chain, observe: bool) -> Result<Self> {
        let (sender, receiver) = mpsc::sync_channel(1);
        let cancellation = Cancellation::default();
        let token = cancellation.clone();
        let pending = Arc::new(AtomicBool::new(false));
        let running = pending.clone();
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
            Some(
                thread::Builder::new()
                    .name("oracle-fifty".into())
                    .spawn(move || {
                        let worker = (|| -> Result<Executor> {
                            Ok(Executor {
                                collections: executor::collection::Collections::new(config.workers),
                                chain_healthy: healthy,
                                store: Store::open(&config.database, config.storage.clone())?,
                                wallet: Wallet::new(&config.wallet),
                                identity: WalletState::new(&Wallet::new(&config.wallet))?,
                                http: HttpWorker::with_limits(
                                    config.credentials.clone(),
                                    config.http.clone(),
                                )?,
                                config,
                                chain,
                                token: token.clone(),
                                after: None,
                                attempting: None,
                                pending_after: None,
                                cooldown: BTreeMap::new(),
                            })
                        })();
                        let Ok(mut worker) = worker else {
                            crate::logging::event("fifty_executor_initialization_failed");
                            return;
                        };
                        while !token.is_cancelled() {
                            match receiver.recv_timeout(Duration::from_millis(100)) {
                                Ok(()) => {}
                                Err(mpsc::RecvTimeoutError::Timeout) => {
                                    if let Err(error) = worker.flush_collections() {
                                        crate::logging::event(&format!(
                                            "collection_commit_deferred {}",
                                            crate::logging::discovery_failure(&error)
                                        ));
                                    }
                                    active_collections
                                        .store(worker.collections_busy(), Ordering::Release);
                                    continue;
                                }
                                Err(_) => break,
                            }
                            if token.is_cancelled() {
                                break;
                            }
                            if let Err(error) = worker.step() {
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
                            }
                            // A pending collection must not suppress healthy scan
                            // pulses; queued work is bounded by the channel.
                            active_collections.store(worker.collections_busy(), Ordering::Release);
                            running.store(false, Ordering::Release);
                        }
                    })?,
            )
        };
        Ok(Self {
            sender,
            pending,
            collecting,
            chain_healthy,
            cancellation,
            handle,
        })
    }
    pub fn set_chain_healthy(&self, healthy: bool) {
        self.chain_healthy.store(healthy, Ordering::Release);
    }
    pub fn pulse(&self) {
        if self.handle.is_some()
            && !self.pending.swap(true, Ordering::AcqRel)
            && self.sender.try_send(()).is_err()
        {
            self.pending.store(false, Ordering::Release);
        }
    }
    pub fn enabled(&self) -> bool {
        self.handle.is_some()
    }
    pub fn idle(&self) -> bool {
        !self.pending.load(Ordering::Acquire) && !self.collecting.load(Ordering::Acquire)
    }
    pub fn cancel(&self) {
        self.cancellation.cancel();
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
#[cfg(test)]
#[path = "fifty_tests.rs"]
mod tests;
