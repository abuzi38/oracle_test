//! Discovery stays on the control thread; collection and publication have bounded owners.
mod discovery;
mod fifty;
mod publication;
mod reconcile;
mod rewards;
mod scheduler;
use crate::{
    chain::{Chain, Reorganization},
    config::{Config, now, text, uint},
    http::{Cancellation, HttpWorker},
    storage::{Store, due_rounds},
    wallet::{Wallet, state::WalletState},
};
use anyhow::{Context, Result, ensure};
use publication::{PublicationTask, PublicationWorker};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::Arc,
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
type RoundKey = (String, u64);
struct Collection {
    handle: Option<JoinHandle<Result<Value>>>,
    cancellation: Cancellation,
}
pub struct Daemon {
    pub store: Store,
    pub chain: Chain,
    pub config: Config,
    pub worker: Arc<HttpWorker>,
    wallet_state: Option<WalletState>,
    broadcast_allowed: bool,
    collections: BTreeMap<RoundKey, Collection>,
    attempted: BTreeMap<RoundKey, u64>,
    last_job: Option<String>,
    publication: PublicationWorker,
    fifty: fifty::FiftyWorker,
    stopping: bool,
    discovery_healthy: bool,
    discovery_more: bool,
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
        let wallet_state = if config.wallet.is_file() && !observe {
            Some(WalletState::new(&Wallet::new(&config.wallet))?)
        } else {
            None
        };
        let publication = PublicationWorker::new(&config, &chain, observe)?;
        let fifty = fifty::FiftyWorker::new(&config, &chain, observe)?;
        Ok(Self {
            store,
            chain,
            config,
            worker,
            wallet_state,
            broadcast_allowed: !observe,
            collections: BTreeMap::new(),
            attempted: BTreeMap::new(),
            last_job: None,
            publication,
            fifty,
            stopping: false,
            discovery_healthy: false,
            discovery_more: false,
        })
    }
    /// Explicit single-owner diagnostics; normal ticks use the publication worker.
    pub fn reconcile(&self, time: u64) -> Result<()> {
        reconcile::Publication {
            store: &self.store,
            chain: &self.chain,
            repair_wallet: None,
            broadcast_allowed: self.broadcast_allowed,
            fee_ceiling: self.config.max_fee_sompi,
            cancellation: &Cancellation::default(),
        }
        .reconcile(time)
    }
    pub fn publish_pending(&self, time: u64) -> Result<()> {
        reconcile::Publication {
            store: &self.store,
            chain: &self.chain,
            repair_wallet: None,
            broadcast_allowed: self.broadcast_allowed,
            fee_ceiling: self.config.max_fee_sompi,
            cancellation: &Cancellation::default(),
        }
        .publish_pending(time)
    }
    pub fn tick(&mut self) -> Result<Value> {
        ensure!(!self.stopping, "daemon is shutting down");
        // A failed tick never inherits a prior catch-up hint and spins on it.
        self.discovery_healthy = false;
        self.discovery_more = false;
        let time = now();
        self.store
            .prune_expired(time as i64)
            .context("discovery phase: prune")?;
        // Neither an in-flight HTTPS request nor outbox RPC can precede discovery.
        let (discovered, discovery_failure) = match self.discover(time) {
            Ok(count) => (count, None),
            Err(error) => {
                let failure = crate::logging::discovery_failure(&error);
                crate::logging::event(&format!("discovery_failed_cursor_retained {}", failure));
                (0, Some(failure))
            }
        };
        let discovery_error = discovery_failure.is_some();
        self.publication.pulse();
        if self.discovery_healthy {
            self.fifty.pulse();
        }
        self.finish_collections()
            .context("discovery phase: collections")?;
        self.schedule(now())
            .context("discovery phase: scheduling")?;
        Ok(
            json!({"discovered":discovered,"discovery_error":discovery_error,"discovery_failure":discovery_failure,"discovery_more":self.discovery_more,"counts":self.store.counts()?,
            "cursor":self.store.get_cursor()?,"collections":self.collections.len(),"publication_queue":self.collections.values().filter(|c|c.handle.is_none()).count()}),
        )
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
        // A signed claim is waiting on accepted-chain disposition. Scan promptly
        // so a competitor's confirmed spend can wake its fresh-head retry; an
        // immature, unsigned intent does not increase idle polling for 24 hours.
        if self
            .store
            .reward_claims()?
            .iter()
            .any(|claim| claim["status"] == "frozen")
        {
            delay = delay.min(Duration::from_secs(1));
        }
        let current = now();
        for row in self.store.fifty_jobs()? {
            if row["status"] != "ready" {
                continue;
            }
            let query = uint(&row["record"]["manifest"]["query_at"])?;
            if query > current {
                delay = delay.min(Duration::from_secs(query - current));
            } else {
                let cell: crate::fifty::ChainCell =
                    serde_json::from_value(row["record"]["job"].clone())?;
                let view = crate::fifty::FiftyAdapter::embedded()?.validate_job(&cell)?;
                let already_answered = self.wallet_state.as_ref().is_some_and(|w| {
                    view.records
                        .iter()
                        .any(|r| hex::encode(&r[..32]) == w.node_key)
                });
                if view.phase < 2 && !already_answered {
                    delay = delay.min(Duration::from_secs(1));
                }
            }
        }
        for record in self.store.jobs()? {
            if record["discovered_anchor"].is_null() {
                continue;
            }
            let t = &record["manifest"]["time"];
            let start = uint(&t["start"])?;
            if current >= uint(&t["end"])? {
                continue;
            }
            if start > current {
                let until = Duration::from_secs(start - current);
                if until > delay {
                    continue;
                }
                delay = delay.min(until);
            }
            let step = uint(&t["step"])?;
            let window = t["window"].as_u64().unwrap_or(step.min(60));
            let deadline = t["deadline"].as_u64().unwrap_or(step.min(120));
            let millis = step
                .min(window)
                .min(deadline)
                .checked_mul(500)
                .context("scan interval overflow")?;
            delay = delay.min(Duration::from_millis(millis).max(Duration::from_millis(100)));
        }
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
    /// Advance ready collections and due rounds without network work on this thread.
    pub fn service_ready(&mut self) -> Result<()> {
        ensure!(!self.stopping, "daemon is shutting down");
        self.finish_collections()?;
        self.schedule(now())
    }
    /// Limited diagnostic runs must service the initial asynchronous stake check
    /// before shutting down. This does not perform another discovery scan or wait
    /// for future query dates; durable observations/outboxes survive the deadline.
    pub fn settle_ready_work(&mut self, grace: Duration) -> Result<()> {
        let end = Instant::now()
            .checked_add(grace)
            .unwrap_or_else(Instant::now);
        loop {
            self.service_ready()?;
            if self.publication.idle() && self.fifty.idle() && self.collections.is_empty() {
                // Readiness may have become true between schedule and this load.
                self.service_ready()?;
                if self.collections.is_empty() {
                    return Ok(());
                }
            }
            if Instant::now() >= end {
                return Ok(());
            }
            thread::sleep(
                Duration::from_millis(5).min(end.saturating_duration_since(Instant::now())),
            );
        }
    }

    /// Drain already scheduled work within grace, then cancel all future actions.
    /// In-flight blocking network calls retain their original request deadlines.
    pub fn shutdown(&mut self, grace: Duration) -> bool {
        if self.stopping {
            return self.publication.join_if_finished()
                && self.fifty.join_if_finished()
                && self
                    .collections
                    .values()
                    .all(|c| c.handle.as_ref().is_none_or(|h| h.is_finished()));
        }
        self.stopping = true;
        let end = Instant::now()
            .checked_add(grace)
            .unwrap_or_else(Instant::now);
        let mut final_pulse = false;
        loop {
            let _ = self.finish_collections();
            if self.collections.is_empty() {
                if !final_pulse {
                    self.publication.pulse();
                    final_pulse = true;
                }
                if self.publication.idle() {
                    break;
                }
            } else {
                final_pulse = false;
            }
            if Instant::now() >= end {
                break;
            }
            thread::sleep(
                Duration::from_millis(10).min(end.saturating_duration_since(Instant::now())),
            );
        }
        self.cancel_round_work();
        self.publication.cancel();
        self.fifty.cancel();
        while (!self.publication.join_if_finished() || !self.fifty.join_if_finished())
            && Instant::now() < end
        {
            thread::sleep(Duration::from_millis(5));
        }
        self.collections
            .retain(|_, c| c.handle.as_ref().is_some_and(|h| !h.is_finished()));
        self.publication.join_if_finished()
            && self.fifty.join_if_finished()
            && self.collections.is_empty()
    }
    fn cancel_round_work(&mut self) {
        for c in self.collections.values() {
            c.cancellation.cancel();
        }
    }
}
impl Drop for Daemon {
    fn drop(&mut self) {
        // Drop cancels immediately; only explicit shutdown authorizes a graceful drain.
        self.cancel_round_work();
        self.publication.cancel();
        self.fifty.cancel();
        if !self.stopping {
            let end = Instant::now() + Duration::from_secs(5);
            while (!self.publication.join_if_finished() || !self.fifty.join_if_finished())
                && Instant::now() < end
            {
                thread::sleep(Duration::from_millis(5));
            }
        }
    }
}
fn in_deadline(record: &Value, index: u64, time: u64) -> Result<bool> {
    let t = &record["manifest"]["time"];
    let target = uint(&t["start"])?
        .checked_add(
            index
                .checked_mul(uint(&t["step"])?)
                .context("round overflow")?,
        )
        .context("round overflow")?;
    let deadline = t["deadline"].as_u64().unwrap_or(uint(&t["step"])?.min(120));
    Ok(time < target.checked_add(deadline).context("deadline overflow")?)
}

#[cfg(test)]
mod tests;
