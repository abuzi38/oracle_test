//! Discovery stays on the control thread; collection and publication have bounded owners.
use crate::delivery::diagnostics::{
    DeliveryObservation, DeliveryObserver, Phase, TerminalDisposition,
};
use crate::operations::diagnostics::{DiagnosticPolicy, LaneId, WaitMonitor};
mod discovery;
mod fifty;
use crate::{
    chain::{Chain, Reorganization},
    config::{Config, now, text, uint},
    delivery::{input_refresh, wallet_reconcile},
    http::{Cancellation, HttpWorker},
    storage::Store,
    transactions::fees as rewards,
    wallet::{Wallet, state::WalletState},
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::Arc,
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
pub struct Daemon {
    pub store: Store,
    pub chain: Chain,
    pub config: Config,
    pub worker: Arc<HttpWorker>,
    wallet_state: Option<WalletState>,
    fifty: fifty::FiftyWorker,
    stopping: bool,
    discovery_healthy: bool,
    discovery_more: bool,
    last_maintenance: Option<Instant>,
    scan_activity: &'static str,
    diagnostic_monitor: WaitMonitor,
}
impl Daemon {
    pub fn new(config: Config, chain: Chain, observe: bool) -> Result<Self> {
        let store = Store::open(&config.database, config.storage.clone())?;
        if store.get_cursor()?.is_none()
            && let Some(start) = &config.start_block
        {
            store.set_cursor(start)?;
        }
        let worker = Arc::new(HttpWorker::with_limits(
            config.credentials.clone(),
            config.http.clone(),
        )?);
        if !observe {
            crate::wallet::operator::ensure_v5_only(&config, &store)?;
        }
        let wallet_state = if config.wallet.is_file() && !observe {
            Some(WalletState::new(&Wallet::new(&config.wallet))?)
        } else {
            None
        };
        let fifty = fifty::FiftyWorker::new(&config, &chain, observe)?;
        Ok(Self {
            store,
            chain,
            config,
            worker,
            wallet_state,
            fifty,
            stopping: false,
            discovery_healthy: false,
            discovery_more: false,
            last_maintenance: None,
            scan_activity: "unchanged",
            diagnostic_monitor: WaitMonitor::default(),
        })
    }
    /// Reconcile supported operator deliveries without automatic resubmission.
    pub fn reconcile(&self, _time: u64) -> Result<()> {
        wallet_reconcile::reconcile(&self.store, &self.chain)
    }
    pub fn tick(&mut self) -> Result<Value> {
        let result = self.tick_once();
        if result.is_err() {
            self.set_discovery_health(false);
            self.discovery_more = false;
        }
        result
    }
    fn set_discovery_health(&mut self, healthy: bool) {
        self.discovery_healthy = healthy;
        self.fifty.set_chain_healthy(healthy);
    }
    fn tick_once(&mut self) -> Result<Value> {
        ensure!(!self.stopping, "daemon is shutting down");
        // An ordinary refresh keeps the last committed view available. A real
        // failure or reorganization invalidates it inside discovery immediately.
        // Failed ticks never inherit a prior catch-up hint and spin on it.
        self.discovery_more = false;
        self.scan_activity = "unchanged";
        let time = now();
        if self
            .last_maintenance
            .is_none_or(|last| last.elapsed() >= Duration::from_secs(self.config.poll_seconds))
        {
            self.store
                .prune_expired(time as i64)
                .context("discovery phase: prune")?;
            self.last_maintenance = Some(Instant::now());
        }
        // Accepted-head commits remain independent of collection and submission.
        let (discovered, discovery_failure) = match self.discover(time) {
            Ok(count) => {
                self.fifty
                    .diagnostics()
                    .serviced(LaneId::Scanner, Instant::now());
                (count, None)
            }
            Err(error) => {
                self.scan_activity = "failed";
                let failure = crate::logging::discovery_failure(&error);
                crate::logging::event(&format!("discovery_failed_cursor_retained {}", failure));
                (0, Some(failure))
            }
        };
        let discovery_error = discovery_failure.is_some();
        if self.discovery_healthy {
            self.fifty.cancel_inactive_collections(&self.store)?;
        }
        if self.discovery_healthy && (!self.fifty.idle() || self.store.has_executor_work(now())?) {
            self.fifty.pulse();
        }
        Ok(
            json!({"discovered":discovered,"discovery_error":discovery_error,"discovery_failure":discovery_failure,"discovery_more":self.discovery_more,"scan_activity":self.scan_activity,"counts":self.store.counts()?,
            "cursor":self.store.get_cursor()?,"profile":crate::fifty_manifest::PROFILE,"fifty_worker_idle":self.fifty.idle()}),
        )
    }
    /// A bounded public observation only; it cannot change delivery policy.
    pub fn diagnostic_event(&mut self, time: Instant) -> Option<String> {
        let diagnostics = self.fifty.diagnostics();
        if let Some(work) = diagnostics.sampled_work()
            && let Some(tx) = work.tx
        {
            // Copy context first. No telemetry/financial lock spans this read.
            let job = hex::encode(work.job.bytes());
            let txid = hex::encode(tx.bytes());
            match self.store.fifty_diagnostic_resolution(&job, &txid) {
                Ok(Some(disposition)) => diagnostics.observe(DeliveryObservation::Resolved {
                    work,
                    disposition: match disposition {
                        crate::storage::FiftyDiagnosticResolution::Confirmed => {
                            TerminalDisposition::Confirmed
                        }
                        crate::storage::FiftyDiagnosticResolution::StoppedUnsent => {
                            TerminalDisposition::StoppedUnsent
                        }
                    },
                }),
                Err(_) => diagnostics.observe(DeliveryObservation::ContextUnavailable {
                    phase: Phase::CheckLocal,
                }),
                Ok(None) => {}
            }
        }
        self.diagnostic_monitor
            .observe(
                diagnostics.snapshot(self.fifty.alive()),
                time,
                &DiagnosticPolicy::from_poll_seconds(self.config.poll_seconds),
            )
            .map(|event| event.render())
    }
    /// Catch up immediately; at the tip this is the safety-scan deadline even
    /// when notifications wake accepted-chain discovery sooner.
    pub fn next_scan_delay(&self) -> Result<Duration> {
        // A committed batch or verified reorganization continues on the next
        // tick. Ordinary failures retain the normal polling interval.
        if self.discovery_more {
            return Ok(Duration::ZERO);
        }
        let mut delay = Duration::from_secs(self.config.poll_seconds);
        if !self.fifty.enabled() {
            return Ok(delay);
        }
        let current = now();
        if let Some(query) = self.store.next_fifty_query(current)? {
            delay = delay.min(Duration::from_secs(query.saturating_sub(current)));
        }
        // The independent executor owns due-work continuations and retry
        // deadlines. A due row alone must not impose a one-second scan loop.
        Ok(delay)
    }
    /// A notification only wakes the next authoritative accepted-chain scan.
    /// Keep worker service and shutdown responsive even when the RPC cannot push.
    pub fn wait_for_scan_event(
        &mut self,
        observed: Option<u64>,
        timeout: Duration,
    ) -> Result<bool> {
        self.service_ready()?;
        if self.discovery_more {
            return Ok(true);
        }
        let timeout = timeout.min(Duration::from_millis(100));
        if self.discovery_healthy
            && let Some(cursor) = observed
        {
            return Ok(self.chain.rpc.wait_for_chain_change(cursor, timeout));
        }
        thread::sleep(timeout);
        Ok(false)
    }
    pub fn service_ready(&mut self) -> Result<()> {
        ensure!(!self.stopping, "daemon is shutting down");
        Ok(())
    }
    pub fn settle_ready_work(&mut self, grace: Duration) -> Result<()> {
        let end = Instant::now()
            .checked_add(grace)
            .unwrap_or_else(Instant::now);
        while !self.fifty.idle() && Instant::now() < end {
            thread::sleep(Duration::from_millis(5));
        }
        Ok(())
    }
    pub fn shutdown(&mut self, grace: Duration) -> bool {
        self.stopping = true;
        self.fifty.cancel();
        let end = Instant::now()
            .checked_add(grace)
            .unwrap_or_else(Instant::now);
        while !self.fifty.join_if_finished() && Instant::now() < end {
            thread::sleep(Duration::from_millis(5));
        }
        self.fifty.join_if_finished()
    }
    fn cancel_round_work(&mut self) { /* Only Fifty2 owns collection; accepted heads are rechecked before signing. */
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        self.fifty.cancel();
    }
}
