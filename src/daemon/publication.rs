//! A single publication owner keeps signing, reservations, and sends ordered off discovery.
use super::*;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Receiver, SyncSender, TrySendError},
};
pub(super) struct PublicationTask {
    pub key: RoundKey,
    pub record: Value,
    pub value: Value,
    pub cancellation: Cancellation,
}
enum Command {
    Prepare(PublicationTask),
    Pulse,
}
pub(super) struct PublicationWorker {
    commands: SyncSender<Command>,
    completed: Receiver<RoundKey>,
    cancellation: Cancellation,
    pulse_pending: Arc<AtomicBool>,
    busy: Arc<AtomicBool>,
    paid_ready: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
    collected: Arc<std::sync::Mutex<Store>>,
}
impl PublicationWorker {
    pub fn new(config: &Config, chain: &Chain, observe: bool) -> Result<Self> {
        let store = Store::open(&config.database, config.storage.clone())?;
        // Collection threads share a dedicated connection only for short durable
        // commits. It is never held while waiting on RPC or the bounded queue.
        let collected = Arc::new(std::sync::Mutex::new(Store::open(
            &config.database,
            config.storage.clone(),
        )?));
        let chain = Chain::with_limits(chain.rpc.clone(), &config.compiler, config.scan.clone())?;
        let rewards = rewards::Rewards::new(config, observe)?;
        let capacity = config
            .workers
            .checked_add(1)
            .context("worker queue capacity overflow")?;
        ensure!(
            capacity <= isize::MAX as usize / std::mem::size_of::<Command>().max(1),
            "worker queue exceeds addressable allocation"
        );
        let (commands, receive) = mpsc::sync_channel(capacity);
        // At most `workers` round owners can exist, so this completion mailbox is bounded by ownership.
        let (completed_send, completed) = mpsc::channel();
        let cancellation = Cancellation::default();
        let token = cancellation.clone();
        let pulse_pending = Arc::new(AtomicBool::new(false));
        let pulse = pulse_pending.clone();
        let busy = Arc::new(AtomicBool::new(false));
        let running = busy.clone();
        let paid_ready = Arc::new(AtomicBool::new(false));
        let verified_stake = paid_ready.clone();
        let fee_ceiling = config.max_fee_sompi;
        let recovery_batch = config.workers;
        let handle = thread::Builder::new()
            .name("oracle-publication".into())
            .spawn(move || {
                let publication = reconcile::Publication {
                    store: &store,
                    chain: &chain,
                    repair_wallet: rewards.as_ref().map(rewards::Rewards::wallet),
                    broadcast_allowed: !observe,
                    fee_ceiling,
                    cancellation: &token,
                };
                let mut outbox_after = None;
                let mut collection_after: Option<RoundKey> = None;
                let mut deferred: std::collections::VecDeque<(PublicationTask, Instant)> =
                    std::collections::VecDeque::new();
                let mut pulse_due = false;
                let mut previous_prepare = false;
                while !token.is_cancelled() {
                    for command in receive.try_iter() {
                        match command {
                            Command::Prepare(task) => deferred.push_back((task, Instant::now())),
                            Command::Pulse => pulse_due = true,
                        }
                    }
                    let ready = deferred.iter().position(|(_, at)| *at <= Instant::now());
                    let command = if pulse_due && (previous_prepare || ready.is_none()) {
                        pulse_due = false;
                        Some(Command::Pulse)
                    } else if let Some(index) = ready {
                        deferred
                            .remove(index)
                            .map(|(task, _)| Command::Prepare(task))
                    } else {
                        None
                    };
                    let Some(command) = command else {
                        match receive.recv_timeout(Duration::from_millis(20)) {
                            Ok(Command::Prepare(task)) => {
                                deferred.push_back((task, Instant::now()))
                            }
                            Ok(Command::Pulse) => pulse_due = true,
                            Err(mpsc::RecvTimeoutError::Timeout) => {}
                            Err(_) => break,
                        }
                        continue;
                    };
                    if token.is_cancelled() {
                        break;
                    }
                    running.store(true, Ordering::Release);
                    match command {
                        Command::Prepare(task) => {
                            previous_prepare = true;
                            let prepared = (|| -> Result<bool> {
                                let current = store
                                    .jobs()?
                                    .into_iter()
                                    .find(|r| r["job_id"] == task.record["job_id"])
                                    .context("collected job missing")?;
                                ensure!(
                                    current["manifest"] == task.record["manifest"]
                                        && current["discovered_anchor"]
                                            == task.record["discovered_anchor"],
                                    "collected job origin changed before preparation"
                                );
                                rewards
                                    .as_ref()
                                    .context("publisher unavailable")?
                                    .prepare_round(&publication, &task)
                            })();
                            match prepared {
                                Ok(false) => deferred
                                    .push_back((task, Instant::now() + Duration::from_millis(20))),
                                outcome => {
                                    if outcome.is_err() {
                                        crate::logging::event(
                                            "round_preparation_failed_or_expired",
                                        );
                                    } else if !token.is_cancelled()
                                        && !task.cancellation.is_cancelled()
                                        && publication.publish_round(&task.key, now()).is_err()
                                    {
                                        crate::logging::event("outbox_publication_failed");
                                    }
                                    // The answer send remains independent. An eligible reward
                                    // gets its first attempt immediately, without another scan.
                                    if outcome.is_ok()
                                        && !token.is_cancelled()
                                        && !task.cancellation.is_cancelled()
                                        && let Some(rewards) = &rewards
                                        && rewards.prepare_next_claim(&publication).is_err()
                                    {
                                        crate::logging::event("reward_claim_preparation_deferred");
                                    }
                                    let _ = completed_send.send(task.key);
                                }
                            }
                        }
                        Command::Pulse => {
                            previous_prepare = false;
                            // Recover exactly the collected value, including after process restart.
                            // Failures before signing never discard a round or recollect its APIs.
                            match store.pending_collected_rounds(now()) {
                                Ok(mut rows) => {
                                    if let Some(last) = &collection_after {
                                        let at = rows
                                            .iter()
                                            .position(|r| {
                                                let key = (
                                                    r["job_id"].as_str().unwrap_or("").to_owned(),
                                                    r["round_index"].as_u64().unwrap_or(0),
                                                );
                                                key > *last
                                            })
                                            .unwrap_or(0);
                                        rows.rotate_left(at);
                                    }
                                    for row in rows.into_iter().take(recovery_batch) {
                                        let key = (
                                            row["job_id"].as_str().unwrap_or("").to_owned(),
                                            row["round_index"].as_u64().unwrap_or(0),
                                        );
                                        collection_after = Some(key.clone());
                                        if deferred.iter().any(|(task, _)| task.key == key) {
                                            continue;
                                        }
                                        deferred.push_back((
                                            PublicationTask {
                                                key,
                                                record: row["record"].clone(),
                                                value: row["observation"].clone(),
                                                cancellation: Cancellation::default(),
                                            },
                                            Instant::now(),
                                        ));
                                    }
                                }
                                Err(_) => {
                                    crate::logging::event("collected_round_recovery_deferred")
                                }
                            }
                            if publication
                                .reconcile_next(now(), &mut outbox_after)
                                .is_err()
                            {
                                crate::logging::event("outbox_reconciliation_failed");
                            }
                            if let Some(rewards) = &rewards
                                && rewards.prepare_next_claim(&publication).is_err()
                            {
                                crate::logging::event("reward_claim_preparation_deferred");
                            }
                            // Resolve config and durable SQL deposits through the same canonical
                            // owner/genesis/UTXO checks used immediately before answer signing.
                            // This RPC work stays off discovery and never loads an observe wallet.
                            let ready = rewards.as_ref().is_some_and(|rewards| {
                                match rewards.scheduler_ready(&chain, &store) {
                                    Ok(ready) => ready,
                                    Err(_) => {
                                        crate::logging::event("paid_stake_verification_deferred");
                                        false
                                    }
                                }
                            });
                            verified_stake.store(ready, Ordering::Release);
                            pulse.store(false, Ordering::Release);
                        }
                    }
                    running.store(false, Ordering::Release);
                }
            })?;
        Ok(Self {
            commands,
            completed,
            cancellation,
            pulse_pending,
            busy,
            paid_ready,
            handle: Some(handle),
            collected,
        })
    }
    pub fn paid_ready(&self) -> bool {
        self.paid_ready.load(Ordering::Acquire)
    }
    pub fn sender(&self) -> PublicationSender {
        PublicationSender {
            commands: self.commands.clone(),
            cancellation: self.cancellation.clone(),
            collected: self.collected.clone(),
        }
    }
    pub fn pulse(&self) {
        if self.cancellation.is_cancelled() || self.pulse_pending.swap(true, Ordering::AcqRel) {
            return;
        }
        if self.commands.try_send(Command::Pulse).is_err() {
            self.pulse_pending.store(false, Ordering::Release);
        }
    }
    pub fn completed(&self) -> Vec<RoundKey> {
        self.completed.try_iter().collect()
    }
    pub fn idle(&self) -> bool {
        !self.busy.load(Ordering::Acquire) && !self.pulse_pending.load(Ordering::Acquire)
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
#[derive(Clone)]
pub(super) struct PublicationSender {
    commands: SyncSender<Command>,
    cancellation: Cancellation,
    collected: Arc<std::sync::Mutex<Store>>,
}
impl PublicationSender {
    pub fn prepare(&self, mut task: PublicationTask) -> Result<()> {
        ensure!(
            !self.cancellation.is_cancelled()
                && !task.cancellation.is_cancelled()
                && in_deadline(&task.record, task.key.1, now())?,
            "publication queue expired or cancelled"
        );
        let t = &task.record["manifest"]["time"];
        let deadline = uint(&t["start"])?
            .checked_add(
                task.key
                    .1
                    .checked_mul(uint(&t["step"])?)
                    .context("round overflow")?,
            )
            .and_then(|target| {
                target.checked_add(
                    t["deadline"]
                        .as_u64()
                        .unwrap_or(uint(&t["step"]).unwrap_or(0).min(120)),
                )
            })
            .context("publication deadline overflow")?;
        {
            let store = self
                .collected
                .lock()
                .map_err(|_| anyhow::anyhow!("collected observation lock poisoned"))?;
            store.save_collected_round(
                &task.key.0,
                task.key.1 as i64,
                &task.record,
                &task.value,
                deadline,
            )?;
            if let Some(saved) = store.collected_round(&task.key.0, task.key.1 as i64)? {
                task.record = saved["record"].clone();
                task.value = saved["observation"].clone();
            }
        }
        loop {
            ensure!(
                !self.cancellation.is_cancelled()
                    && !task.cancellation.is_cancelled()
                    && in_deadline(&task.record, task.key.1, now())?,
                "publication queue expired or cancelled"
            );
            match self.commands.try_send(Command::Prepare(task)) {
                Ok(()) => return Ok(()),
                Err(TrySendError::Full(Command::Prepare(returned))) => task = returned,
                Err(TrySendError::Disconnected(_)) => anyhow::bail!("publication worker stopped"),
                Err(TrySendError::Full(Command::Pulse)) => {
                    unreachable!("preparation command returned")
                }
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
}
